//! The SASL exchange, from the opening `AUTHENTICATE` to the server's verdict.

use obby_proto::Message;

use super::{Client, Event};
use crate::sasl::{self, Credentials, SaslFailure, SaslState};

impl Client {
    /// Open the exchange, if there is one to open. True when we are now waiting on the server.
    pub(super) fn start_sasl_if_wanted(&mut self) -> bool {
        if self.sasl != SaslState::Idle || !self.caps.has("sasl") {
            return false;
        }
        let Some(credentials) = self.config.sasl.clone() else {
            return false;
        };
        let mechanism = credentials.mechanism();
        if !sasl::offers(self.caps.value("sasl"), mechanism) {
            self.sasl = SaslState::Settled;
            self.events.push_back(Event::SaslFailed {
                reason: SaslFailure::NoSharedMechanism,
            });
            return false;
        }
        self.sasl = SaslState::Offered;
        self.send_line(&Message::new("AUTHENTICATE", [mechanism]));
        true
    }

    pub(super) fn handle_authenticate(&mut self, message: &Message) {
        let Some(challenge) = sasl::decode_challenge(message.param(0).unwrap_or("+")) else {
            self.finish_sasl(Some(SaslFailure::Aborted));
            return;
        };
        match self.sasl {
            SaslState::Offered => self.begin_sasl_response(),
            SaslState::ScramChallenged => self.answer_scram_challenge(&challenge),
            SaslState::ScramProved => self.verify_scram_server(&challenge),
            _ => {}
        }
    }

    /// Answer the server's invitation with whatever the mechanism opens with.
    fn begin_sasl_response(&mut self) {
        let Some(credentials) = self.config.sasl.clone() else {
            return;
        };
        if let Credentials::Scram {
            username,
            password,
            nonce,
        } = &credentials
        {
            let scram = crate::scram::Scram::new(username, password, nonce);
            let first = scram.client_first();
            self.scram = Some(scram);
            self.sasl = SaslState::ScramChallenged;
            self.send_sasl(&first);
            return;
        }
        self.sasl = SaslState::Responded;
        self.send_sasl(&credentials.response());
    }

    /// Prove we know the password, over the salt and nonce the server just sent.
    fn answer_scram_challenge(&mut self, challenge: &[u8]) {
        let Some(scram) = self.scram.as_mut() else {
            self.finish_sasl(Some(SaslFailure::Aborted));
            return;
        };
        match scram.client_final(challenge) {
            Ok(response) => {
                self.sasl = SaslState::ScramProved;
                self.send_sasl(&response);
            }
            Err(_) => self.finish_sasl(Some(SaslFailure::Rejected)),
        }
    }

    /// Check that the server knows the password too.
    ///
    /// Skipping this is how a server that never knew it convinces us that it did, so a failure here
    /// aborts rather than continuing.
    fn verify_scram_server(&mut self, challenge: &[u8]) {
        let Some(scram) = self.scram.as_ref() else {
            self.finish_sasl(Some(SaslFailure::Aborted));
            return;
        };
        if scram.verify(challenge).is_err() {
            self.scram = None;
            self.finish_sasl(Some(SaslFailure::ServerNotVerified));
            return;
        }
        self.scram = None;
        self.sasl = SaslState::Responded;
        // an empty response closes the exchange and lets the server send its verdict
        self.send_line(&Message::new("AUTHENTICATE", ["+"]));
    }

    fn send_sasl(&mut self, payload: &[u8]) {
        for line in sasl::encode_response(payload) {
            self.send_line(&Message::new("AUTHENTICATE", [line]));
        }
    }

    /// End the exchange either way and release the `CAP END` that was waiting on it.
    pub(super) fn finish_sasl(&mut self, failure: Option<SaslFailure>) {
        if self.sasl == SaslState::Settled {
            return;
        }
        self.sasl = SaslState::Settled;
        if let Some(reason) = failure {
            self.events.push_back(Event::SaslFailed { reason });
        }
        self.finish_negotiation_if_settled();
    }
}

/// Map a SASL error numeric onto why it failed.
pub(super) fn sasl_failure(command: &str) -> Option<SaslFailure> {
    match command {
        "904" => Some(SaslFailure::Rejected),
        "905" => Some(SaslFailure::TooLong),
        "906" => Some(SaslFailure::Aborted),
        "907" => Some(SaslFailure::AlreadyAuthenticated),
        _ => None,
    }
}
