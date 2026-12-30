//! Random bytes, grown from a seed the host supplies.
//!
//! The engine reads no operating system state, so it cannot find entropy on its own. The host hands
//! over 32 bytes from the platform's generator and everything the engine has to invent, from a
//! login nonce to an encryption key, comes from here.

use core::fmt;

use hmac::{Hmac, Mac as _};
use sha2::Sha256;
use zeroize::Zeroizing;

const NEXT_KEY: u8 = 0;
const OUTPUT: u8 = 1;

/// A generator the host seeds.
///
/// Every request ends by replacing the key with a value derived from it, so reading the state later
/// does not reveal bytes already handed out.
pub(crate) struct Random {
    key: Zeroizing<[u8; 32]>,
}

impl Random {
    /// Start from 32 bytes of the platform's own randomness.
    ///
    /// Two generators started from one seed hand out the same bytes, so a seed is used once.
    pub(crate) fn seeded(seed: [u8; 32]) -> Self {
        Self {
            key: Zeroizing::new(seed),
        }
    }

    /// Mix in 32 more bytes of the platform's randomness.
    ///
    /// The state so far stays part of the next one, so a host that hands over the same seed twice
    /// never gets the same bytes twice.
    pub(crate) fn reseed(&mut self, seed: [u8; 32]) {
        self.key = self.mac(&[&seed]);
    }

    /// Fill `out` with random bytes.
    pub(crate) fn fill(&mut self, out: &mut [u8]) {
        for (index, chunk) in (0u64..).zip(out.chunks_mut(32)) {
            let block = self.derive(OUTPUT, index);
            for (byte, random) in chunk.iter_mut().zip(block.iter()) {
                *byte = *random;
            }
        }
        self.key = self.derive(NEXT_KEY, 0);
    }

    /// `N` random bytes.
    pub(crate) fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        self.fill(&mut out);
        out
    }

    fn derive(&self, purpose: u8, index: u64) -> Zeroizing<[u8; 32]> {
        self.mac(&[&[purpose], &index.to_be_bytes()])
    }

    fn mac(&self, parts: &[&[u8]]) -> Zeroizing<[u8; 32]> {
        let mut out = Zeroizing::new([0u8; 32]);
        // HMAC takes a key of any length, so this always runs
        if let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(self.key.as_slice()) {
            for part in parts {
                mac.update(part);
            }
            out.copy_from_slice(&mac.finalize().into_bytes());
        }
        out
    }
}

impl fmt::Debug for Random {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Random(..)")
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn the_same_seed_gives_the_same_bytes() {
        let mut first = Random::seeded([7; 32]);
        let mut second = Random::seeded([7; 32]);
        assert_eq!(first.bytes::<100>(), second.bytes::<100>());
        assert_eq!(first.bytes::<5>(), second.bytes::<5>());
    }

    #[test]
    fn different_seeds_give_different_bytes() {
        assert_ne!(
            Random::seeded([7; 32]).bytes::<32>(),
            Random::seeded([8; 32]).bytes::<32>()
        );
    }

    #[test]
    fn seeding_again_with_the_same_seed_gives_other_bytes() {
        let mut random = Random::seeded([7; 32]);
        let first = random.bytes::<32>();
        random.reseed([7; 32]);
        let second = random.bytes::<32>();
        random.reseed([7; 32]);
        let third = random.bytes::<32>();
        assert!(first != second && second != third && first != third);
    }

    #[test]
    fn seeding_again_depends_on_the_new_seed() {
        let reseeded = |seed| {
            let mut random = Random::seeded([7; 32]);
            random.reseed(seed);
            random.bytes::<32>()
        };
        assert_ne!(reseeded([1; 32]), reseeded([2; 32]));
    }

    #[test]
    fn no_block_repeats_within_a_request_or_across_requests() {
        let mut random = Random::seeded([7; 32]);
        let first = random.bytes::<64>();
        let second = random.bytes::<64>();
        let mut blocks: Vec<&[u8]> = first.chunks(32).chain(second.chunks(32)).collect();
        blocks.sort_unstable();
        blocks.dedup();
        assert_eq!(blocks.len(), 4);
    }

    #[test]
    fn the_state_left_behind_is_not_the_state_that_made_the_bytes() {
        let mut random = Random::seeded([7; 32]);
        let given = random.bytes::<32>();
        let mut replayed = Random::seeded(*random.key);
        assert_ne!(replayed.bytes::<32>(), given);
        assert_ne!(*random.key, given);
    }

    #[test]
    fn printing_it_shows_no_state() {
        let random = Random::seeded([0xab; 32]);
        assert_eq!(alloc::format!("{random:?}"), "Random(..)");
    }
}
