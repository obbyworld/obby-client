//! What SASL puts on the wire: mechanisms, payloads and how they are cut into lines.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::secret::Secret;

/// The most base64 one `AUTHENTICATE` line may carry.
pub(crate) const CHUNK: usize = 400;

/// What to authenticate with.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
#[cfg_attr(feature = "ts", ts(rename = "SaslCredentials"))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "mechanism", rename_all = "snake_case", deny_unknown_fields)
)]
#[non_exhaustive]
pub enum Credentials {
    /// A username and password, by SCRAM when the server offers it.
    ///
    /// Without SCRAM, or for an account the server has no SCRAM keys for, the password itself goes
    /// out by PLAIN, over an encrypted link.
    Password {
        /// The account to log in as.
        username: String,
        /// Its password.
        password: Secret,
    },
    /// Authenticate with the TLS client certificate the host already presented.
    External,
    /// Prove we know the password without sending it, per RFC 7677.
    ///
    /// The password never crosses the wire, a recording of the exchange cannot be replayed, and the
    /// server has to prove it knows the password too. The nonce comes from
    /// [`crate::Client::seed_random`].
    Scram {
        /// The account to log in as.
        username: String,
        /// Its password.
        password: Secret,
    },
    /// A token from an identity provider, by `IRCV3BEARER` or `OAUTHBEARER`.
    Bearer {
        /// The token.
        token: Secret,
        /// What the token is.
        kind: TokenKind,
        /// The provider's name on this server, which an opaque token needs.
        provider: Option<String>,
    },
    /// A passkey. The server's challenge reaches the host as [`crate::LoginStep::Passkey`].
    Passkey {
        /// The account to log in as.
        username: String,
    },
    /// Log in as nobody in particular, on a server that has guests.
    Anonymous,
}

/// What a bearer token is, in the words `IRCV3BEARER` uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum TokenKind {
    /// A signed token the server checks on its own.
    Jwt,
    /// An OAuth 2.0 access token.
    Oauth2,
    /// A token only its provider can read, so the server asks the provider about it.
    Opaque,
}

impl TokenKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Jwt => "jwt",
            Self::Oauth2 => "oauth2",
            Self::Opaque => "opaque",
        }
    }
}

/// A SASL mechanism we speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mechanism {
    Plain,
    Scram,
    External,
    Ircv3Bearer,
    OauthBearer,
    Passkey,
    Anonymous,
}

impl Mechanism {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Plain => "PLAIN",
            Self::Scram => "SCRAM-SHA-256",
            Self::External => "EXTERNAL",
            Self::Ircv3Bearer => "IRCV3BEARER",
            Self::OauthBearer => "OAUTHBEARER",
            Self::Passkey => "DRAFT-WEBAUTHN-BIO",
            Self::Anonymous => "ANONYMOUS",
        }
    }

    /// True when a server's list of mechanisms has this one.
    pub(crate) fn is_in(self, offered: &str) -> bool {
        offered
            .split(',')
            .any(|offer| offer.eq_ignore_ascii_case(self.name()))
    }

    /// True when whoever reads the line can log in as us afterwards.
    pub(crate) fn sends_secret(self) -> bool {
        matches!(self, Self::Plain | Self::Ircv3Bearer | Self::OauthBearer)
    }
}

impl Credentials {
    /// The account they name, when they name one.
    pub(crate) fn username(&self) -> Option<&str> {
        match self {
            Self::Password { username, .. }
            | Self::Scram { username, .. }
            | Self::Passkey { username } => Some(username),
            Self::External | Self::Bearer { .. } | Self::Anonymous => None,
        }
    }

    /// The mechanism to log in with, or `None` when the server offers none of ours.
    ///
    /// A server that names no mechanisms gets asked for the most common one and answers for itself.
    pub(crate) fn mechanism(&self, offered: Option<&str>) -> Option<Mechanism> {
        let ours: &[Mechanism] = match self {
            Self::Password { .. } => &[Mechanism::Scram, Mechanism::Plain],
            Self::Scram { .. } => &[Mechanism::Scram],
            Self::External => &[Mechanism::External],
            Self::Bearer { .. } => &[Mechanism::Ircv3Bearer, Mechanism::OauthBearer],
            Self::Passkey { .. } => &[Mechanism::Passkey],
            Self::Anonymous => &[Mechanism::Anonymous],
        };
        match offered {
            None | Some("") => ours.last().copied(),
            Some(list) => ours.iter().copied().find(|mechanism| mechanism.is_in(list)),
        }
    }
}

/// `PLAIN`, with no authorisation identity, which asks to be whoever we authenticate as.
pub(crate) fn plain(username: &str, password: &Secret) -> Vec<u8> {
    alloc::format!("\0{username}\0{}", password.expose()).into_bytes()
}

/// `IRCV3BEARER`, where the authorisation identity names the provider.
pub(crate) fn ircv3_bearer(token: &Secret, kind: TokenKind, provider: Option<&str>) -> Vec<u8> {
    let provider = provider.unwrap_or_default();
    alloc::format!("{provider}\0{}\0{}", kind.as_str(), token.expose()).into_bytes()
}

/// `OAUTHBEARER`, from RFC 7628.
pub(crate) fn oauth_bearer(token: &Secret, provider: Option<&str>) -> Vec<u8> {
    let identity = provider.map_or_else(String::new, |name| {
        alloc::format!("a={}", crate::scram::escape_name(name))
    });
    alloc::format!("n,{identity},\u{1}auth=Bearer {}\u{1}\u{1}", token.expose()).into_bytes()
}

/// The first message of the passkey exchange, which names the account.
pub(crate) fn passkey_opening(username: &str) -> Vec<u8> {
    let mut name = String::new();
    for letter in username.chars() {
        match letter {
            '"' | '\\' => name.extend(['\\', letter]),
            letter if letter < ' ' => {
                // writing to a string always succeeds
                let _ = write!(name, "\\u{:04x}", u32::from(letter));
            }
            letter => name.push(letter),
        }
    }
    alloc::format!("{{\"username\":\"{name}\"}}").into_bytes()
}

/// Split a response into the payloads of consecutive `AUTHENTICATE` lines.
///
/// An empty response is a single `+`. A response whose base64 is an exact multiple of the chunk size
/// is followed by a `+`, because otherwise the server cannot tell the last full chunk from a
/// continuation and waits forever.
pub(crate) fn encode_response(payload: &[u8]) -> Vec<String> {
    if payload.is_empty() {
        return alloc::vec!["+".to_string()];
    }
    let encoded = encode(payload);
    let mut lines: Vec<String> = chunks(&encoded).collect();
    if encoded.len().is_multiple_of(CHUNK) {
        lines.push("+".to_string());
    }
    lines
}

pub(crate) fn encode(payload: &[u8]) -> String {
    BASE64.encode(payload)
}

/// Cut text that is all ASCII into pieces one line can carry.
pub(crate) fn chunks(text: &str) -> impl Iterator<Item = String> + '_ {
    text.as_bytes()
        .chunks(CHUNK)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
}

/// Decode a whole server challenge.
pub(crate) fn decode_challenge(encoded: &str) -> Option<Vec<u8>> {
    BASE64.decode(encoded).ok()
}

/// Why a login ended without succeeding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum SaslFailure {
    /// The server refused the account or its password, token or certificate.
    Rejected,
    /// The server refused the second factor.
    CodeRejected,
    /// 905: the response was longer than the server accepts.
    TooLong,
    /// The exchange was aborted before it finished, by the server or by the host.
    Aborted,
    /// 907: this connection already authenticated.
    AlreadyAuthenticated,
    /// The server offers no login right now, or none before connecting. This passes when its
    /// account services come back, so [`crate::Event::ReconnectAfter`] follows as after any loss.
    NotOffered,
    /// The server offers no mechanism we can speak.
    NoSharedMechanism,
    /// The server could not prove it knows the password, so it is not the server it claims.
    ServerNotVerified,
    /// The link is not encrypted, so whoever is on the way could read the password.
    InsecureLink,
    /// The server lets nobody in without an account, and we have no login.
    AccountRequired,
    /// The server wants another server password.
    ServerPasswordRejected,
    /// The server let us in before the login finished.
    Unfinished,
    /// The host never called [`crate::Client::seed_random`], which this mechanism needs.
    NoRandomness,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_frames_the_response_with_null_separators() {
        assert_eq!(plain("alice", &"hunter2".into()), b"\0alice\0hunter2");
    }

    #[test]
    fn a_bearer_token_names_its_provider_and_kind() {
        assert_eq!(
            ircv3_bearer(&"tok".into(), TokenKind::Opaque, Some("github")),
            b"github\0opaque\0tok"
        );
        assert_eq!(
            ircv3_bearer(&"tok".into(), TokenKind::Jwt, None),
            b"\0jwt\0tok"
        );
        assert_eq!(
            oauth_bearer(&"tok".into(), None),
            b"n,,\x01auth=Bearer tok\x01\x01"
        );
        assert_eq!(
            oauth_bearer(&"tok".into(), Some("a,b")),
            b"n,a=a=2Cb,\x01auth=Bearer tok\x01\x01"
        );
    }

    #[test]
    fn a_username_cannot_break_out_of_the_passkey_message() {
        assert_eq!(passkey_opening("alice"), b"{\"username\":\"alice\"}");
        assert_eq!(
            passkey_opening("a\"b\\\u{1}"),
            b"{\"username\":\"a\\\"b\\\\\\u0001\"}"
        );
    }

    #[test]
    fn a_short_response_is_one_line() {
        let lines = encode_response(b"\0alice\0hunter2");
        assert_eq!(lines.len(), 1);
        assert_eq!(
            decode_challenge(&lines[0]).as_deref(),
            Some(&b"\0alice\0hunter2"[..])
        );
    }

    #[test]
    fn a_long_response_splits_at_four_hundred() {
        // 300 bytes encode to exactly 400 base64 characters, so one more byte spills to a second line
        let lines = encode_response(&[b'x'; 301]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), CHUNK);
        assert!(lines[1].len() < CHUNK);
    }

    #[test]
    fn an_exact_multiple_gets_a_trailing_plus() {
        // without this the server cannot tell a final full chunk from a continuation
        let lines = encode_response(&[b'x'; 300]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), CHUNK);
        assert_eq!(lines[1], "+");
    }

    #[test]
    fn the_chunks_rejoin_into_the_original() {
        let payload: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let joined: String = encode_response(&payload)
            .into_iter()
            .filter(|line| line != "+")
            .collect();
        assert_eq!(decode_challenge(&joined).as_deref(), Some(&payload[..]));
    }

    #[test]
    fn a_password_takes_the_safest_mechanism_on_offer() {
        let password = Credentials::Password {
            username: "alice".into(),
            password: "hunter2".into(),
        };
        let chosen = |offered| password.mechanism(offered);
        assert_eq!(chosen(Some("PLAIN,SCRAM-SHA-256")), Some(Mechanism::Scram));
        assert_eq!(chosen(Some("plain,EXTERNAL")), Some(Mechanism::Plain));
        assert_eq!(chosen(Some("EXTERNAL")), None);
        assert_eq!(
            chosen(None),
            Some(Mechanism::Plain),
            "no list means the server did not say"
        );
        assert_eq!(chosen(Some("")), Some(Mechanism::Plain));
    }

    #[test]
    fn scram_never_falls_back_to_sending_the_password() {
        let scram = Credentials::Scram {
            username: "alice".into(),
            password: "hunter2".into(),
        };
        assert_eq!(scram.mechanism(Some("PLAIN,EXTERNAL")), None);
    }

    #[test]
    fn a_password_never_appears_in_a_debug_rendering() {
        let rendered = alloc::format!(
            "{:?}",
            Credentials::Password {
                username: "alice".into(),
                password: "hunter2".into(),
            }
        );
        assert!(!rendered.contains("hunter2"), "got: {rendered}");
        assert!(rendered.contains("alice"), "the username is not the secret");
    }
}
