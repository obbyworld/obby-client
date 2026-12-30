//! Long-term identities, their fingerprints, and the primitives the handshake and ratchet share.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use super::{Error, RandomSource};

/// A secret that is wiped when it goes out of scope.
pub(super) type Secret = Zeroizing<[u8; 32]>;

/// An X25519 pair.
#[derive(Clone)]
pub(super) struct KeyPair {
    pub(super) secret: Secret,
    pub(super) public: [u8; 32],
}

impl KeyPair {
    pub(super) fn generate(random: &mut impl RandomSource) -> Self {
        Self::from_secret(random_secret(random))
    }

    fn from_secret(secret: Secret) -> Self {
        let public = PublicKey::from(&StaticSecret::from(*secret)).to_bytes();
        Self { secret, public }
    }

    /// The secret two pairs share, refusing a public key that would make it predictable.
    pub(super) fn agree(&self, public: &[u8; 32]) -> Result<Secret, Error> {
        let shared = StaticSecret::from(*self.secret).diffie_hellman(&PublicKey::from(*public));
        if shared.was_contributory() {
            Ok(Zeroizing::new(shared.to_bytes()))
        } else {
            Err(Error)
        }
    }
}

fn random_secret(random: &mut impl RandomSource) -> Secret {
    let mut secret = Zeroizing::new([0u8; 32]);
    random.fill_bytes(secret.as_mut_slice());
    secret
}

/// Who we are to everyone we write to: an agreement pair and a signing pair.
pub(super) struct Identity {
    pub(super) agreement: KeyPair,
    signing: Secret,
    signing_public: [u8; 32],
}

impl Identity {
    pub(super) fn generate(random: &mut impl RandomSource) -> Self {
        let agreement = random_secret(random);
        let signing = random_secret(random);
        Self::from_secrets(agreement, signing)
    }

    pub(super) fn from_secrets(agreement: Secret, signing: Secret) -> Self {
        let signing_public = SigningKey::from_bytes(&signing).verifying_key().to_bytes();
        Self {
            agreement: KeyPair::from_secret(agreement),
            signing,
            signing_public,
        }
    }

    pub(super) fn signing_secret(&self) -> &Secret {
        &self.signing
    }

    pub(super) fn signing_public(&self) -> [u8; 32] {
        self.signing_public
    }

    pub(super) fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of_signing_key(&self.signing_public)
    }

    pub(super) fn sign(&self, parts: &[&[u8; 32]]) -> [u8; 64] {
        SigningKey::from_bytes(&self.signing)
            .sign(&joined(parts))
            .to_bytes()
    }
}

fn joined(parts: &[&[u8; 32]]) -> Vec<u8> {
    parts.iter().flat_map(|part| part.iter().copied()).collect()
}

/// Check that whoever holds `signing_public` signed these keys, in this order.
pub(super) fn verify(
    signing_public: &[u8; 32],
    parts: &[&[u8; 32]],
    signature: &[u8; 64],
) -> Result<(), Error> {
    VerifyingKey::from_bytes(signing_public)
        .and_then(|key| key.verify_strict(&joined(parts), &Signature::from_bytes(signature)))
        .map_err(|_| Error)
}

/// The first 16 bytes of the SHA-256 of a signing key, which is what people compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Fingerprint([u8; 16]);

impl Fingerprint {
    pub(super) fn of_signing_key(signing_public: &[u8; 32]) -> Self {
        let mut bytes = [0u8; 16];
        for (byte, digest) in bytes.iter_mut().zip(Sha256::digest(signing_public)) {
            *byte = digest;
        }
        Self(bytes)
    }

    /// Eight groups of four uppercase hex digits, the form two people read to each other.
    pub(super) fn safety_number(self) -> String {
        let mut out = String::with_capacity(39);
        for (index, pair) in self.0.chunks(2).enumerate() {
            if index > 0 {
                out.push(' ');
            }
            for byte in pair {
                let _ = write!(out, "{byte:02X}");
            }
        }
        out
    }

    /// Whether this is the key behind a number the user was looking at.
    pub(super) fn is_shown_as(self, safety_number: &str) -> bool {
        Self::from_safety_number(safety_number) == Some(self)
    }

    pub(super) fn from_safety_number(text: &str) -> Option<Self> {
        let nibbles: Vec<u8> = text
            .chars()
            .filter(|c| *c != ' ')
            .map(|c| c.to_digit(16).and_then(|digit| u8::try_from(digit).ok()))
            .collect::<Option<_>>()?;
        if nibbles.len() != 32 {
            return None;
        }
        let mut bytes = [0u8; 16];
        for (byte, pair) in bytes.iter_mut().zip(nibbles.chunks(2)) {
            *byte = pair.iter().fold(0, |high, low| (high << 4) | low);
        }
        Some(Self(bytes))
    }
}

/// Derive `N` bytes for one purpose.
pub(super) fn hkdf<const N: usize>(
    salt: &[u8; 32],
    input: &[u8],
    purpose: &[u8],
) -> Result<Zeroizing<[u8; N]>, Error> {
    let mut out = Zeroizing::new([0u8; N]);
    Hkdf::<Sha256>::new(Some(salt), input)
        .expand(purpose, out.as_mut_slice())
        .map_err(|_| Error)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    #[test]
    fn a_safety_number_reads_back_as_the_same_fingerprint() {
        let print = Fingerprint::of_signing_key(&[9; 32]);
        assert_eq!(
            Fingerprint::from_safety_number(&print.safety_number()),
            Some(print)
        );
    }

    #[test]
    fn a_safety_number_that_is_too_short_or_not_hex_is_refused() {
        for text in ["", "6951 BE32", &"Z".repeat(32), &"é".repeat(16)] {
            assert_eq!(Fingerprint::from_safety_number(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_signature_covers_every_key_and_their_order() {
        let identity = Identity::generate(&mut Random::seeded([1; 32]));
        let public = identity.signing_public();
        let signature = identity.sign(&[&[1; 32], &[2; 32]]);
        assert_eq!(verify(&public, &[&[1; 32], &[2; 32]], &signature), Ok(()));
        assert_eq!(
            verify(&public, &[&[2; 32], &[1; 32]], &signature),
            Err(Error)
        );
        assert_eq!(
            verify(&[3; 32], &[&[1; 32], &[2; 32]], &signature),
            Err(Error)
        );
    }

    #[test]
    fn a_degenerate_public_key_never_becomes_a_shared_secret() {
        let pair = KeyPair::generate(&mut Random::seeded([1; 32]));
        assert_eq!(pair.agree(&[0; 32]).err(), Some(Error));
    }
}
