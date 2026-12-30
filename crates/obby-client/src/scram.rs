//! SCRAM-SHA-256, from RFC 5802 and RFC 7677.
//!
//! The password never crosses the wire. Each side proves it knows a key derived from the password
//! and a salt the server chose, over a nonce both sides contributed to, so a recording of the
//! exchange cannot be replayed and a server compromise does not hand over the password itself.
//!
//! Only the `SCRAM-SHA-256` mechanism without channel binding is implemented, which is the one IRC
//! servers offer. The `n,,` prefix below is the GS2 header saying exactly that.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::sasl::{SaslFailure, decode_challenge, encode};
use crate::secret::Secret;

/// The most iterations we will run.
///
/// The count comes from the server, so a hostile one could otherwise ask for billions and hang the
/// client in a loop it cannot interrupt.
const MAX_ITERATIONS: u32 = 1_000_000;

/// The fewest iterations we accept, which is the least RFC 7677 allows.
///
/// A hostile server that asks for one gets a proof it can guess passwords against cheaply.
const MIN_ITERATIONS: u32 = 4096;

/// An exchange in progress.
///
/// Holds what the first message committed to, so the second can be checked against it.
#[derive(Debug)]
pub(crate) struct Scram {
    /// What we sent, minus the GS2 header, which the signature is computed over.
    client_first_bare: String,
    /// Our half of the nonce, which the server must echo back.
    client_nonce: String,
    password: Secret,
    /// The signature the server owes us, once it had our proof.
    expected: Option<Hmac<Sha256>>,
}

impl Scram {
    /// Start an exchange with a nonce that is letters and digits, and new for every attempt.
    pub(crate) fn new(username: &str, password: &Secret, nonce: &str) -> Self {
        Self {
            client_first_bare: alloc::format!("n={},r={nonce}", escape_name(username)),
            client_nonce: nonce.to_string(),
            password: password.clone(),
            expected: None,
        }
    }

    /// The first message to send, including the GS2 header saying we do not use channel binding.
    pub(crate) fn client_first(&self) -> Vec<u8> {
        alloc::format!("n,,{}", self.client_first_bare).into_bytes()
    }

    /// Answer the server's first message with our proof.
    pub(crate) fn client_final(&mut self, server_first: &[u8]) -> Result<Vec<u8>, SaslFailure> {
        let server_first = accepted(server_first)?;
        self.prove(server_first)
            .ok_or(SaslFailure::ServerNotVerified)
    }

    /// The proof, or nothing when the server's message is one an honest server never sends.
    fn prove(&mut self, server_first: &str) -> Option<Vec<u8>> {
        let nonce = field(server_first, 'r')?;
        // the server extends our nonce rather than replacing it, and a server that does not is
        // either confused or replaying somebody else's exchange at us
        if !nonce.starts_with(&self.client_nonce) || nonce == self.client_nonce {
            return None;
        }
        let iterations: u32 = field(server_first, 'i')?.parse().ok()?;
        if !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations) {
            return None;
        }
        let salt = decode_challenge(field(server_first, 's')?)?;
        let salted = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(
            self.password.expose().as_bytes(),
            &salt,
            iterations,
        );

        // `c=biws` is base64 of the `n,,` header we opened with, echoed so the server can check
        // that nobody rewrote it in flight
        let client_final_bare = alloc::format!("c=biws,r={nonce}");
        let exchange = alloc::format!(
            "{},{server_first},{client_final_bare}",
            self.client_first_bare
        );
        let server_key = hmac(&salted, b"Server Key")?.finalize().into_bytes();
        self.expected = Some(hmac(&server_key, exchange.as_bytes())?);

        let client_key = hmac(&salted, b"Client Key")?.finalize().into_bytes();
        let signature = hmac(&Sha256::digest(client_key), exchange.as_bytes())?
            .finalize()
            .into_bytes();
        let proof: Vec<u8> = client_key
            .iter()
            .zip(signature)
            .map(|(key, signature)| key ^ signature)
            .collect();
        Some(alloc::format!("{client_final_bare},p={}", encode(&proof)).into_bytes())
    }

    /// Check the server's closing message.
    ///
    /// This is the half most implementations skip, and skipping it means a server that never knew
    /// the password can still convince the client it did.
    pub(crate) fn verify(self, server_final: &[u8]) -> Result<(), SaslFailure> {
        let server_final = accepted(server_final)?;
        field(server_final, 'v')
            .and_then(decode_challenge)
            .zip(self.expected)
            .and_then(|(given, expected)| expected.verify_slice(&given).ok())
            .ok_or(SaslFailure::ServerNotVerified)
    }
}

/// The text of a server message, unless it says that the server refuses us.
fn accepted(message: &[u8]) -> Result<&str, SaslFailure> {
    let message = core::str::from_utf8(message).map_err(|_| SaslFailure::ServerNotVerified)?;
    if field(message, 'e').is_some() {
        return Err(SaslFailure::Rejected);
    }
    Ok(message)
}

/// HMAC-SHA-256 over one message. It takes a key of any length, so this is always `Some`.
fn hmac(key: &[u8], message: &[u8]) -> Option<Hmac<Sha256>> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).ok()?;
    mac.update(message);
    Some(mac)
}

/// Read one `k=value` field out of a comma-separated SCRAM message.
fn field(message: &str, key: char) -> Option<&str> {
    message
        .split(',')
        .find_map(|part| part.strip_prefix(key)?.strip_prefix('='))
}

/// Escape the two characters a username may not carry literally.
///
/// A `,` or `=` would otherwise end the field or start a new one, letting a username rewrite the
/// message around it.
pub(crate) fn escape_name(username: &str) -> String {
    username.replace('=', "=3D").replace(',', "=2C")
}

/// The server's half, for tests of an exchange whose nonce we made up.
#[cfg(test)]
pub(crate) mod server {
    use super::*;

    const SALT: &str = "W22ZaJ0SNY7soEsUEjb6gQ==";

    pub(crate) fn first(client_first: &str) -> String {
        let nonce = field(client_first, 'r').expect("the client sent a nonce");
        alloc::format!("r={nonce}server,s={SALT},i={MIN_ITERATIONS}")
    }

    pub(crate) fn last(password: &str, client_first: &str, client_final: &str) -> String {
        let first_bare = client_first.trim_start_matches("n,,");
        let (final_bare, _) = client_final.rsplit_once(",p=").expect("a proof");
        let exchange = alloc::format!("{first_bare},{},{final_bare}", first(client_first));
        let salt = decode_challenge(SALT).expect("a salt");
        let salted =
            pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.as_bytes(), &salt, MIN_ITERATIONS);
        let key = hmac(&salted, b"Server Key").expect("a key").finalize();
        let signature = hmac(&key.into_bytes(), exchange.as_bytes()).expect("a signature");
        alloc::format!("v={}", encode(&signature.finalize().into_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example from RFC 7677 section 3.
    const CLIENT_NONCE: &str = "rOprNGfwEbeRWgbNEkqO";
    const SERVER_FIRST: &str =
        "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
    const SERVER_FINAL: &[u8] = b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=";

    fn example() -> Scram {
        Scram::new("user", &"pencil".into(), CLIENT_NONCE)
    }

    fn proved() -> Scram {
        let mut scram = example();
        scram
            .client_final(SERVER_FIRST.as_bytes())
            .expect("the example server message is well formed");
        scram
    }

    #[test]
    fn the_first_message_carries_the_user_and_our_nonce() {
        assert_eq!(
            example().client_first(),
            b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO"
        );
    }

    #[test]
    fn the_proof_matches_the_published_example() {
        let proof = example()
            .client_final(SERVER_FIRST.as_bytes())
            .expect("the example server message is well formed");
        assert_eq!(
            core::str::from_utf8(&proof).expect("utf8"),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=",
            "RFC 7677 publishes this exact proof, so a mismatch means the derivation is wrong"
        );
    }

    #[test]
    fn only_a_server_that_knows_the_password_is_accepted() {
        assert_eq!(
            proved().verify(SERVER_FINAL),
            Ok(()),
            "RFC 7677 publishes this exact signature"
        );
        for wrong in [
            "v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "v=6rri",
            "v=",
            "",
        ] {
            assert_eq!(
                proved().verify(wrong.as_bytes()),
                Err(SaslFailure::ServerNotVerified),
                "{wrong}"
            );
        }
        assert_eq!(
            example().verify(SERVER_FINAL),
            Err(SaslFailure::ServerNotVerified),
            "the server has nothing to sign before our proof"
        );
    }

    #[test]
    fn a_message_no_honest_server_sends_gets_no_proof() {
        let salt = "s=W22ZaJ0SNY7soEsUEjb6gQ==";
        for message in [
            String::new(),
            "nonsense".into(),
            alloc::format!("r=somebodyelsesnonce,{salt},i=4096"),
            alloc::format!("r={CLIENT_NONCE},{salt},i=4096"),
            alloc::format!("r={CLIENT_NONCE}x,{salt},i=4095"),
            alloc::format!("r={CLIENT_NONCE}x,{salt},i=0"),
            alloc::format!("r={CLIENT_NONCE}x,{salt},i=4000000000"),
            alloc::format!("r={CLIENT_NONCE}x,s=notbase64!,i=4096"),
        ] {
            assert_eq!(
                example().client_final(message.as_bytes()),
                Err(SaslFailure::ServerNotVerified),
                "{message}"
            );
        }
    }

    #[test]
    fn a_server_that_refuses_us_says_so_in_either_message() {
        let refusal = b"e=invalid-proof";
        assert_eq!(example().client_final(refusal), Err(SaslFailure::Rejected));
        assert_eq!(proved().verify(refusal), Err(SaslFailure::Rejected));
    }

    #[test]
    fn a_username_cannot_rewrite_the_message_around_it() {
        let scram = Scram::new("ev,il=user", &"pencil".into(), CLIENT_NONCE);
        let first = String::from_utf8(scram.client_first()).expect("utf8");
        assert!(first.contains("n=ev=2Cil=3Duser"));
        assert_eq!(
            first.matches(',').count(),
            3,
            "the header's two commas plus the one before r=, and none smuggled in by the name"
        );
    }
}
