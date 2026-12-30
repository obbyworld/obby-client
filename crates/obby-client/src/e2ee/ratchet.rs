//! The Double Ratchet: every message gets a key of its own, and lost or reordered ones still open.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::keys::{KeyPair, Secret, hkdf};
use super::{Error, RandomSource, base64_encode};

/// How many missing messages one message may claim. The web client uses the same limit.
const MAX_SKIP: u32 = 1000;

/// How many keys of missing messages we hold for one session before the oldest is dropped.
const MAX_SKIPPED_KEYS: usize = 2000;

/// We pad to a multiple of this, so the ciphertext shows a size bucket and not a length.
const PAD_BLOCK: usize = 64;

/// One message: the header everyone can read, and the ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RatchetMessage {
    /// The sender's current ratchet key.
    pub(super) dh: [u8; 32],
    /// How many messages the sender's previous chain held.
    pub(super) pn: u32,
    /// The position in the current chain.
    pub(super) n: u32,
    pub(super) ct: Vec<u8>,
}

/// One side of a session.
#[derive(Clone)]
pub(super) struct Ratchet {
    root: Secret,
    own: KeyPair,
    theirs: Option<[u8; 32]>,
    sending: Option<Secret>,
    receiving: Option<Secret>,
    sent: u32,
    received: u32,
    previous_sent: u32,
    skipped: SkippedKeys,
}

impl Ratchet {
    /// The side that answered an offer can send at once, to the key the offer signed.
    pub(super) fn for_answering_side(
        secret: &Secret,
        theirs: [u8; 32],
        random: &mut impl RandomSource,
    ) -> Result<Self, Error> {
        let own = KeyPair::generate(random);
        let (root, sending) = advance_root(secret, &own.agree(&theirs)?)?;
        Ok(Self {
            theirs: Some(theirs),
            sending: Some(sending),
            ..Self::new(root, own)
        })
    }

    /// The side that offered has to read one message before it can send.
    pub(super) fn for_offering_side(secret: Secret, own: KeyPair) -> Self {
        Self::new(secret, own)
    }

    fn new(root: Secret, own: KeyPair) -> Self {
        Self {
            root,
            own,
            theirs: None,
            sending: None,
            receiving: None,
            sent: 0,
            received: 0,
            previous_sent: 0,
            skipped: SkippedKeys::default(),
        }
    }

    pub(super) fn encrypt(&mut self, plaintext: &[u8]) -> Result<RatchetMessage, Error> {
        let chain = self.sending.as_ref().ok_or(Error)?;
        let (key, next) = advance_chain(chain)?;
        let mut message = RatchetMessage {
            dh: self.own.public,
            pn: self.previous_sent,
            n: self.sent,
            ct: Vec::new(),
        };
        let (cipher, nonce) = cipher(&key)?;
        message.ct = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: &pad(plaintext),
                    aad: header(&message).as_bytes(),
                },
            )
            .map_err(|_| Error)?;
        self.sent = self.sent.checked_add(1).ok_or(Error)?;
        self.sending = Some(next);
        Ok(message)
    }

    /// Open a message. A message that does not open leaves the session exactly as it was, so a
    /// forged one can neither use up a stored key nor put the two sides out of step.
    pub(super) fn decrypt(
        &mut self,
        message: &RatchetMessage,
        random: &mut impl RandomSource,
    ) -> Result<Vec<u8>, Error> {
        let mut trial = self.clone();
        let key = trial.key_for(message, random)?;
        let plaintext = open(&key, message)?;
        *self = trial;
        Ok(plaintext)
    }

    fn key_for(
        &mut self,
        message: &RatchetMessage,
        random: &mut impl RandomSource,
    ) -> Result<Secret, Error> {
        if let Some(key) = self.skipped.take((message.dh, message.n)) {
            return Ok(key);
        }
        if self.theirs != Some(message.dh) {
            self.skip_to(message.pn)?;
            self.turn(message.dh, random)?;
        }
        self.skip_to(message.n)?;
        let chain = self.receiving.as_ref().ok_or(Error)?;
        let (key, next) = advance_chain(chain)?;
        self.receiving = Some(next);
        self.received = self.received.checked_add(1).ok_or(Error)?;
        Ok(key)
    }

    /// Store the key of every message between where we are and `position`.
    fn skip_to(&mut self, position: u32) -> Result<(), Error> {
        let (Some(theirs), Some(mut chain)) = (self.theirs, self.receiving.clone()) else {
            return Ok(());
        };
        if position.saturating_sub(self.received) > MAX_SKIP {
            return Err(Error);
        }
        while self.received < position {
            let (key, next) = advance_chain(&chain)?;
            self.skipped.insert((theirs, self.received), key);
            self.received += 1;
            chain = next;
        }
        self.receiving = Some(chain);
        Ok(())
    }

    /// Take up the peer's new ratchet key and answer it with a new one of ours.
    fn turn(&mut self, theirs: [u8; 32], random: &mut impl RandomSource) -> Result<(), Error> {
        self.previous_sent = self.sent;
        self.sent = 0;
        self.received = 0;
        self.theirs = Some(theirs);
        let (root, receiving) = advance_root(&self.root, &self.own.agree(&theirs)?)?;
        self.own = KeyPair::generate(random);
        let (root, sending) = advance_root(&root, &self.own.agree(&theirs)?)?;
        self.root = root;
        self.receiving = Some(receiving);
        self.sending = Some(sending);
        Ok(())
    }
}

type SkippedId = ([u8; 32], u32);

/// The keys of messages that have not arrived, oldest first.
#[derive(Clone, Default)]
struct SkippedKeys {
    by_id: BTreeMap<SkippedId, Secret>,
    order: VecDeque<SkippedId>,
}

impl SkippedKeys {
    fn insert(&mut self, id: SkippedId, key: Secret) {
        if self.by_id.insert(id, key).is_none() {
            self.order.push_back(id);
        }
        while self.order.len() > MAX_SKIPPED_KEYS {
            if let Some(oldest) = self.order.pop_front() {
                self.by_id.remove(&oldest);
            }
        }
    }

    fn take(&mut self, id: SkippedId) -> Option<Secret> {
        let key = self.by_id.remove(&id)?;
        self.order.retain(|held| *held != id);
        Some(key)
    }
}

fn advance_root(root: &Secret, agreed: &Secret) -> Result<(Secret, Secret), Error> {
    let both: Zeroizing<[u8; 64]> = hkdf(root, agreed.as_slice(), b"obby.world/e2ee root")?;
    let (mut next, mut chain) = (Zeroizing::new([0; 32]), Zeroizing::new([0; 32]));
    let (left, right) = both.split_at(32);
    next.copy_from_slice(left);
    chain.copy_from_slice(right);
    Ok((next, chain))
}

/// The key of the message at this position, and the chain that yields the next one.
fn advance_chain(chain: &Secret) -> Result<(Secret, Secret), Error> {
    let derive = |step: u8| {
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(chain.as_slice()).map_err(|_| Error)?;
        mac.update(&[step]);
        Ok(Zeroizing::new(mac.finalize().into_bytes().into()))
    };
    Ok((derive(1)?, derive(2)?))
}

/// A message key encrypts one message, so the nonce comes from it and never travels.
fn cipher(message_key: &Secret) -> Result<(XChaCha20Poly1305, XNonce), Error> {
    let key: Secret = hkdf(&[0; 32], message_key.as_slice(), b"obby.world/e2ee message")?;
    let nonce: Zeroizing<[u8; 24]> =
        hkdf(&[0; 32], message_key.as_slice(), b"obby.world/e2ee nonce")?;
    Ok((
        XChaCha20Poly1305::new(Key::from_slice(key.as_slice())),
        *XNonce::from_slice(nonce.as_slice()),
    ))
}

fn open(message_key: &Secret, message: &RatchetMessage) -> Result<Vec<u8>, Error> {
    let (cipher, nonce) = cipher(message_key)?;
    let mut padded = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &message.ct,
                aad: header(message).as_bytes(),
            },
        )
        .map_err(|_| Error)?;
    let end = padded
        .iter()
        .rposition(|byte| *byte != 0)
        .filter(|end| padded.get(*end) == Some(&0x80))
        .ok_or(Error)?;
    padded.truncate(end);
    Ok(padded)
}

/// The header as the ciphertext authenticates it, which is text and not the bytes of the key.
fn header(message: &RatchetMessage) -> String {
    alloc::format!("{}.{}.{}", base64_encode(message.dh), message.pn, message.n)
}

fn pad(plaintext: &[u8]) -> Zeroizing<Vec<u8>> {
    let length = (plaintext.len() / PAD_BLOCK + 1) * PAD_BLOCK;
    let mut padded = Zeroizing::new(Vec::with_capacity(length));
    padded.extend_from_slice(plaintext);
    padded.push(0x80);
    padded.resize(length, 0);
    padded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    fn pair() -> (Ratchet, Ratchet, Random) {
        let mut random = Random::seeded([3; 32]);
        let shared = Zeroizing::new([9; 32]);
        let offered = KeyPair::generate(&mut random);
        let mut bob = Ratchet::for_answering_side(&shared, offered.public, &mut random)
            .expect("a fresh key agrees");
        let mut alice = Ratchet::for_offering_side(shared, offered);
        let first = bob.encrypt(b"").expect("encrypts");
        alice.decrypt(&first, &mut random).expect("decrypts");
        (alice, bob, random)
    }

    #[test]
    fn messages_open_in_any_order_and_across_a_turn() {
        let (mut alice, mut bob, mut random) = pair();
        let sent: Vec<_> = [b"one", b"two", b"six"]
            .iter()
            .map(|text| alice.encrypt(*text).expect("encrypts"))
            .collect();
        let [one, two, six] = sent.as_slice() else {
            unreachable!()
        };
        assert_eq!(bob.decrypt(six, &mut random), Ok(b"six".to_vec()));
        let answer = bob.encrypt(b"turn").expect("encrypts");
        assert_eq!(alice.decrypt(&answer, &mut random), Ok(b"turn".to_vec()));
        let later = alice.encrypt(b"later").expect("encrypts");
        assert_eq!(bob.decrypt(&later, &mut random), Ok(b"later".to_vec()));
        assert_eq!(bob.decrypt(one, &mut random), Ok(b"one".to_vec()));
        assert_eq!(bob.decrypt(two, &mut random), Ok(b"two".to_vec()));
    }

    #[test]
    fn a_message_opens_once() {
        let (mut alice, mut bob, mut random) = pair();
        let message = alice.encrypt(b"hi").expect("encrypts");
        assert!(bob.decrypt(&message, &mut random).is_ok());
        assert!(bob.decrypt(&message, &mut random).is_err());
    }

    #[test]
    fn a_forged_message_leaves_the_session_working() {
        let (mut alice, mut bob, mut random) = pair();
        let real = alice.encrypt(b"real").expect("encrypts");
        for forge in [
            |m: &mut RatchetMessage| m.ct = alloc::vec![0; 80],
            |m: &mut RatchetMessage| m.n = 40,
            |m: &mut RatchetMessage| m.pn = 40,
            |m: &mut RatchetMessage| m.dh = [8; 32],
            |m: &mut RatchetMessage| m.dh = [0; 32],
            |m: &mut RatchetMessage| m.ct.clear(),
        ] {
            let mut forged = real.clone();
            forge(&mut forged);
            assert!(bob.decrypt(&forged, &mut random).is_err());
        }
        assert_eq!(bob.decrypt(&real, &mut random), Ok(b"real".to_vec()));
    }

    #[test]
    fn a_message_cannot_claim_endless_missing_ones() {
        let (mut alice, mut bob, mut random) = pair();
        for _ in 0..MAX_SKIP {
            alice.encrypt(b"lost").expect("encrypts");
        }
        let far = alice.encrypt(b"far").expect("encrypts");
        let too_far = alice.encrypt(b"too far").expect("encrypts");
        assert_eq!(bob.decrypt(&too_far, &mut random), Err(Error));
        assert_eq!(bob.skipped.by_id.len(), 0, "nothing is stored for it");
        assert_eq!(bob.decrypt(&far, &mut random), Ok(b"far".to_vec()));
    }

    #[test]
    fn the_keys_of_missing_messages_are_bounded() {
        let (mut alice, mut bob, mut random) = pair();
        for _ in 0..4 {
            for _ in 0..900 {
                alice.encrypt(b"lost").expect("encrypts");
            }
            let seen = alice.encrypt(b"seen").expect("encrypts");
            bob.decrypt(&seen, &mut random).expect("decrypts");
        }
        assert_eq!(bob.skipped.by_id.len(), MAX_SKIPPED_KEYS);
        assert_eq!(bob.skipped.order.len(), MAX_SKIPPED_KEYS);
    }

    #[test]
    fn padding_shows_a_bucket_and_always_grows() {
        for (length, padded) in [(0, 64), (63, 64), (64, 128), (65, 128)] {
            assert_eq!(pad(&alloc::vec![b'x'; length]).len(), padded);
        }
    }
}
