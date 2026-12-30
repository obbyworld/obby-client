//! Encrypted private chats, speaking the wire the web client speaks.
//!
//! Each file holds one part: `keys` and `handshake` agree on a secret, `ratchet` turns it into one
//! key per message, `wire` and `fragments` carry the frames, `file` seals attachments, and `chats`
//! is the state machine that decides who may read what and when plain text may leave.
//!
//! The published <https://github.com/obbyworld/extensions/blob/main/e2ee.md> and the wire differ in
//! two places. The payload always rides the client tag, and a message body holds only the marker.
//! The vectors in `tests/vectors/e2ee.json` came from the web client's own code, so they decide.

mod chats;
mod file;
mod fragments;
mod handshake;
mod keys;
mod peer;
mod ratchet;
mod saved;
mod since;
mod wire;

#[cfg(test)]
mod chats_tests;
#[cfg(test)]
mod vectors;

pub use chats::WithheldReason;
pub(crate) use chats::{Body, Carrier, Chats, Env, MAX_TEXT_BYTES, Opened, Output};
pub use file::{EncryptedFile, FileError, MAX_FILE_BYTES, SealedFile, decrypt_file};
pub(crate) use file::{caption_needs_its_own_message, seal as seal_file};
pub use peer::{EncryptionAction, EncryptionProblem, EncryptionState};
pub use saved::{KeysProblem, SavedIdentity, SavedKeys, SavedPeer};
pub(crate) use wire::{BODY_MARKER, TAG, fragment_id};

use alloc::string::String;
use alloc::vec::Vec;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use crate::random::Random;

/// A handshake or a message did not open.
///
/// It carries no reason, since everything that can go wrong gets the same treatment, and the other
/// side must not learn what it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Error;

/// Where the handshake and the ratchet take their keys from.
pub(crate) trait RandomSource {
    /// Fill `out` with bytes fit for a key.
    fn fill_bytes(&mut self, out: &mut [u8]);
}

impl RandomSource for Random {
    fn fill_bytes(&mut self, out: &mut [u8]) {
        self.fill(out);
    }
}

/// The web client strips padding off nothing it sends but reads values that lost theirs.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

fn base64_encode(bytes: impl AsRef<[u8]>) -> String {
    BASE64.encode(bytes)
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    BASE64.decode(text).ok()
}

fn base64_array<const N: usize>(text: &str) -> Option<[u8; N]> {
    base64_decode(text)?.try_into().ok()
}
