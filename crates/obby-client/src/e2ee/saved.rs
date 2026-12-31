//! What a host stores between runs: who we are, and whose keys we have seen.
//!
//! Session keys are never saved, so a stolen store opens no message that was already sent.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use zeroize::Zeroizing;

use super::keys::{Fingerprint, Identity};
use super::{base64_array, base64_encode};
use crate::secret::Secret;

/// The version of [`SavedKeys`] this engine writes.
pub(super) const SAVED_KEYS_VERSION: u32 = 1;

/// Our identity and everyone's pinned key, as the host stores them for one network.
///
/// The host keeps this in the platform's protected store. The default value means that this is the
/// first run and there is nothing to lose, so an empty store that should not be empty is for the
/// host to notice before it passes one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct SavedKeys {
    /// The version of this shape, which is 1 when this engine wrote it.
    pub version: u32,
    /// Who we are, absent until the first encrypted chat.
    pub identity: Option<SavedIdentity>,
    /// Everyone we have encrypted with or tried to.
    pub peers: Vec<SavedPeer>,
}

impl Default for SavedKeys {
    fn default() -> Self {
        Self {
            version: SAVED_KEYS_VERSION,
            identity: None,
            peers: Vec::new(),
        }
    }
}

/// The two private keys that make up our identity, as base64.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct SavedIdentity {
    /// The X25519 private key.
    pub agreement_key: Secret,
    /// The Ed25519 private key.
    pub signing_key: Secret,
}

/// What we remember about one person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct SavedPeer {
    /// Their nick.
    pub nick: String,
    /// The key we saw them use, as the number people compare.
    pub safety_number: Option<String>,
    /// True when the user compared the number with them.
    pub verified: bool,
    /// True while the chat is one the user encrypts. Plain text to them is refused.
    pub encrypted: bool,
    /// The nick they changed this one for, until one of us uses this one again.
    #[cfg_attr(feature = "serde", serde(default))]
    pub renamed_to: Option<String>,
}

/// Why saved keys could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum KeysProblem {
    /// A newer engine wrote them.
    UnsupportedVersion,
    /// A key in them is not a key.
    Malformed,
    /// They remember people and not who we are, so the identity was lost.
    IdentityMissing,
}

impl SavedKeys {
    /// What to load when the stored keys could not be read.
    ///
    /// The engine then refuses to send anything private and says why, where an empty value would
    /// pass for a first run and let plain text out to somebody the user encrypts with.
    ///
    /// ```
    /// use obby_client::{Client, Config, Event, KeysProblem, SavedKeys};
    ///
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.load_keys(SavedKeys::malformed());
    /// let reason = KeysProblem::Malformed;
    /// assert_eq!(client.poll_event(), Some(Event::KeysRejected { reason }));
    /// ```
    pub fn malformed() -> Self {
        Self {
            identity: Some(SavedIdentity {
                agreement_key: Secret::from(""),
                signing_key: Secret::from(""),
            }),
            ..Self::default()
        }
    }

    /// Our identity, or `None` on a first run.
    pub(super) fn open_identity(&self) -> Result<Option<Identity>, KeysProblem> {
        if self.version != SAVED_KEYS_VERSION {
            return Err(KeysProblem::UnsupportedVersion);
        }
        match &self.identity {
            Some(saved) => saved.open().ok_or(KeysProblem::Malformed).map(Some),
            None if self.peers.iter().any(|peer| peer.safety_number.is_some()) => {
                Err(KeysProblem::IdentityMissing)
            }
            None => Ok(None),
        }
    }
}

impl SavedIdentity {
    pub(super) fn of(identity: &Identity) -> Self {
        let encode = |secret: &Zeroizing<[u8; 32]>| Secret::from(base64_encode(secret.as_slice()));
        Self {
            agreement_key: encode(&identity.agreement.secret),
            signing_key: encode(identity.signing_secret()),
        }
    }

    fn open(&self) -> Option<Identity> {
        let decode = |text: &Secret| base64_array(text.expose()).map(Zeroizing::new);
        Some(Identity::from_secrets(
            decode(&self.agreement_key)?,
            decode(&self.signing_key)?,
        ))
    }
}

impl SavedPeer {
    /// The pinned key. A number that does not read back is a store somebody damaged.
    pub(super) fn pin(&self) -> Result<Option<Fingerprint>, KeysProblem> {
        self.safety_number
            .as_deref()
            .map(|text| Fingerprint::from_safety_number(text).ok_or(KeysProblem::Malformed))
            .transpose()
    }

    pub(super) fn new(nick: &str, pin: Option<Fingerprint>) -> Self {
        Self {
            nick: nick.to_string(),
            safety_number: pin.map(Fingerprint::safety_number),
            verified: false,
            encrypted: false,
            renamed_to: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    #[test]
    fn an_identity_survives_being_saved() {
        let identity = Identity::generate(&mut Random::seeded([1; 32]));
        let saved = SavedKeys {
            identity: Some(SavedIdentity::of(&identity)),
            ..SavedKeys::default()
        };
        let opened = saved.open_identity().expect("reads").expect("is there");
        assert_eq!(opened.fingerprint(), identity.fingerprint());
        assert_eq!(opened.agreement.public, identity.agreement.public);
    }

    #[test]
    fn printing_saved_keys_shows_no_key() {
        let identity = SavedIdentity::of(&Identity::generate(&mut Random::seeded([1; 32])));
        let printed = alloc::format!("{identity:?}");
        assert!(!printed.contains(identity.agreement_key.expose()));
        assert!(!printed.contains(identity.signing_key.expose()));
    }
}
