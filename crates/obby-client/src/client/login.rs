//! Logging in before the server lets us in, and stopping when that cannot happen.
//!
//! `CAP END` waits for the login to succeed. When it fails we stop there, so a connection that was
//! meant to have an account never joins a channel as a guest.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use obby_proto::RawMessage;

use super::link::{AfterLoss, Transport};
use super::{Client, ConnectionPhase, Event};
use crate::sasl::{self, CHUNK, Mechanism, SaslCredentials, SaslFailure, TokenKind};
use crate::scram::Scram;
use crate::secret::Secret;
use crate::timer::{Deadline, LOGIN_STEP_MS};

/// The most a server may send as one challenge, across all its lines.
const MAX_CHALLENGE: usize = 8 * 1024;

/// Something only the person or their device can give, which the login waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum LoginStep {
    /// The password was right and the account has a second factor. Answer with a
    /// [`LoginAnswer::Code`], or with a [`LoginAnswer::Bearer`] when the factor is a linked login.
    Totp,
    /// Sign this with the passkey and answer with a [`LoginAnswer::Passkey`].
    Passkey {
        /// The server's challenge, as the JSON a `WebAuthn` API takes.
        challenge: String,
    },
}

/// What a host answers a [`LoginStep`] with.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum LoginAnswer {
    /// The code an authenticator app shows.
    Code {
        /// The code.
        code: Secret,
    },
    /// What the passkey signed.
    Passkey {
        /// JSON with `credentialId`, `authenticatorData`, `clientDataJSON` and `signature`.
        response: String,
    },
    /// A token from the provider linked to the account.
    Bearer {
        /// The token.
        token: Secret,
        /// What the token is.
        kind: TokenKind,
        /// The provider's name on this server.
        provider: Option<String>,
    },
    /// Give up on this login.
    Cancel,
}

/// How far a login has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Idle,
    /// The mechanism is named, and the server has to invite the response.
    Opened(Mechanism),
    /// Our first SCRAM message is sent, and the salt has to come back.
    ScramSent,
    /// Our proof is sent, and the server has to prove itself in return.
    ScramProved,
    /// The passkey's account is named, and the challenge has to come back.
    PasskeyNamed,
    /// The host is asked for the passkey's signature.
    AskedPasskey,
    /// The host is asked for the second factor.
    AskedSecondFactor,
    /// The second factor's mechanism is named, and the server has to invite the answer.
    SecondFactorOpened,
    /// Everything is sent, and the verdict has to come back.
    Responded(Mechanism),
    /// The account we asked for, or its code, waits for the server.
    Registering,
    /// The account waits for the person to send a code, or better values than the refused ones.
    AskedRegistration,
    Settled,
}

/// One login, from the first `AUTHENTICATE` to the verdict.
#[derive(Debug, Default)]
pub(super) struct Login {
    stage: Stage,
    scram: Option<Scram>,
    /// The pieces of a challenge that came across several lines.
    challenge: String,
    second_factor: Option<LoginAnswer>,
    /// What we asked the host for last.
    asked: Option<LoginStep>,
}

impl Login {
    /// What the login waits for the host to give.
    pub(super) fn waits_for(&self) -> Option<LoginStep> {
        let is_asked = matches!(self.stage, Stage::AskedPasskey | Stage::AskedSecondFactor);
        self.asked.clone().filter(|_| is_asked)
    }

    fn in_flight(&self) -> bool {
        !self.registers() && !matches!(self.stage, Stage::Idle | Stage::Settled)
    }

    fn registers(&self) -> bool {
        matches!(self.stage, Stage::Registering | Stage::AskedRegistration)
    }

    /// Add one line of a challenge. `Ok(None)` while more lines are due.
    fn take_challenge(&mut self, piece: &str) -> Result<Option<Vec<u8>>, SaslFailure> {
        if piece != "+" {
            if self.challenge.len().saturating_add(piece.len()) > MAX_CHALLENGE {
                return Err(SaslFailure::Aborted);
            }
            self.challenge.push_str(piece);
            if piece.len() >= CHUNK {
                return Ok(None);
            }
        }
        sasl::decode_challenge(&core::mem::take(&mut self.challenge))
            .map(Some)
            .ok_or(SaslFailure::Aborted)
    }
}

impl Client {
    /// Give the engine 32 bytes of the platform's own randomness, new ones for each connection.
    ///
    /// SCRAM logins need it, and stop with [`SaslFailure::NoRandomness`] without it.
    pub fn seed_random(&mut self, seed: [u8; 32]) {
        match &mut self.random {
            Some(random) => random.reseed(seed),
            None => self.random = Some(crate::random::Random::seeded(seed)),
        }
    }

    /// True when the nick and the user name wait until the login is through.
    pub(super) fn holds_registration(&self) -> bool {
        self.wants_account() || self.would_leak_server_password()
    }

    fn wants_account(&self) -> bool {
        self.config.sasl.is_some() || self.config.register.is_some()
    }

    pub(super) fn may_send_secrets(&self) -> bool {
        self.link.transport == Transport::Encrypted || self.config.allow_insecure_login
    }

    fn would_leak_server_password(&self) -> bool {
        self.config.password.is_some() && !self.may_send_secrets()
    }

    /// Start the login when there is one to do. True once nothing keeps registration waiting.
    pub(super) fn login_is_settled(&mut self) -> bool {
        if self.login.stage != Stage::Idle {
            return self.login.stage == Stage::Settled;
        }
        if self.would_leak_server_password() {
            self.fail_login(SaslFailure::InsecureLink);
            return false;
        }
        let opened = if self.config.register.is_some() {
            self.open_registration()
        } else if let Some(credentials) = self.config.sasl.clone() {
            self.open_login(&credentials)
        } else {
            return true;
        };
        if let Err(reason) = opened {
            self.fail_login(reason);
        }
        self.login.stage == Stage::Settled
    }

    /// Register the account while the server still holds the connection back, or leave it for after
    /// the welcome when the server only takes it then.
    fn open_registration(&mut self) -> Result<(), SaslFailure> {
        if !self.offers_registration() {
            return Err(SaslFailure::NotOffered);
        }
        if !self.may_send_secrets() {
            return Err(SaslFailure::InsecureLink);
        }
        if !self.registers_before_welcome() {
            self.login.stage = Stage::Settled;
            return Ok(());
        }
        self.introduce_ourselves();
        self.login.stage = Stage::AskedRegistration;
        self.timers.clear(&Deadline::Login);
        self.register_from_config();
        Ok(())
    }

    /// Register the account now that the server let us in, when it takes one only then.
    pub(super) fn register_after_welcome(&mut self) {
        if self.config.register.is_none() || self.registers_before_welcome() {
            return;
        }
        self.login.stage = Stage::AskedRegistration;
        self.register_from_config();
        if self.login.stage == Stage::AskedRegistration {
            self.await_the_person();
        }
    }

    /// True while our channels wait for the account.
    pub(super) fn is_registering(&self) -> bool {
        self.login.registers()
    }

    /// A registration that holds us back went out, so the server is next.
    pub(super) fn await_registration(&mut self) {
        if self.login.registers() {
            self.await_server(Stage::Registering);
        }
    }

    /// The registration needs a code or better values, which take a person as long as they take.
    ///
    /// Once the server let us in, only the code is worth waiting for.
    pub(super) fn await_the_person(&mut self) {
        if !self.login.registers() {
            return;
        }
        if self.phase == ConnectionPhase::Registered && !self.waits_for_code() {
            self.settle_login();
            return;
        }
        self.login.stage = Stage::AskedRegistration;
        self.timers.clear(&Deadline::Login);
    }

    pub(super) fn registration_is_through(&mut self) {
        if self.login.registers() {
            self.settle_login();
        }
    }

    fn open_login(&mut self, credentials: &SaslCredentials) -> Result<(), SaslFailure> {
        if !self.caps.has("sasl") {
            return Err(SaslFailure::NotOffered);
        }
        let mechanism = credentials
            .mechanism(self.caps.value("sasl"))
            .ok_or(SaslFailure::NoSharedMechanism)?;
        if mechanism.sends_secret() && !self.may_send_secrets() {
            return Err(SaslFailure::InsecureLink);
        }
        self.name_mechanism(mechanism.name(), Stage::Opened(mechanism));
        Ok(())
    }

    fn name_mechanism(&mut self, name: &str, next: Stage) {
        self.send_line(&RawMessage::new("AUTHENTICATE", [name]));
        self.await_server(next);
    }

    /// Wait for the server's next step, for as long as one step may take.
    fn await_server(&mut self, stage: Stage) {
        self.login.stage = stage;
        self.arm_login();
    }

    pub(super) fn arm_login(&mut self) {
        self.timers.set(
            Deadline::Login,
            self.monotonic_ms.saturating_add(LOGIN_STEP_MS),
        );
    }

    /// Ask for something only the person can give, unless their answer would leave in the clear.
    fn ask_host(&mut self, stage: Stage, step: LoginStep) {
        if !self.may_send_secrets() {
            self.fail_login(SaslFailure::InsecureLink);
            return;
        }
        self.login.stage = stage;
        self.timers.clear(&Deadline::Login);
        self.login.asked = Some(step.clone());
        self.events.push_back(Event::LoginStep { step });
    }

    /// Handle whatever a server says about a login. False when the line is about something else.
    pub(super) fn handle_login_reply(&mut self, message: &RawMessage) -> bool {
        let registered = self.phase == ConnectionPhase::Registered;
        match message.command.as_str() {
            "900" => self.handle_logged_in(message),
            "901" => {
                self.model.me.account = None;
                self.events.push_back(Event::LoggedOut);
            }
            "903" => self.finish_login(),
            "902" | "904" => self.refuse_login(SaslFailure::Rejected),
            "905" => self.refuse_login(SaslFailure::TooLong),
            "906" => self.refuse_login(SaslFailure::Aborted),
            "907" => self.refuse_login(SaslFailure::AlreadyAuthenticated),
            "908" => self.refuse_login(SaslFailure::NoSharedMechanism),
            "464" if !registered => self.fail_login(SaslFailure::ServerPasswordRejected),
            "421" if message.param(1) == Some("CAP") && self.waits_for_capabilities() => {
                self.fail_login(SaslFailure::NotOffered);
            }
            command if command.eq_ignore_ascii_case("AUTHENTICATE") => {
                self.handle_authenticate(message.param(0).unwrap_or("+"));
            }
            _ => return false,
        }
        true
    }

    fn waits_for_capabilities(&self) -> bool {
        self.holds_registration() && self.phase == ConnectionPhase::Negotiating && !self.link.listed
    }

    fn handle_authenticate(&mut self, piece: &str) {
        if !self.login.in_flight() {
            return;
        }
        if piece.eq_ignore_ascii_case("2FA-REQUIRED") {
            if matches!(self.login.stage, Stage::Responded(_)) {
                self.ask_host(Stage::AskedSecondFactor, LoginStep::Totp);
            }
            return;
        }
        let step = match self.login.take_challenge(piece) {
            Ok(None) => return,
            Ok(Some(challenge)) => self.answer_challenge(&challenge),
            Err(reason) => Err(reason),
        };
        if let Err(reason) = step {
            self.fail_login(reason);
        }
    }

    fn answer_challenge(&mut self, challenge: &[u8]) -> Result<(), SaslFailure> {
        match self.login.stage {
            Stage::Opened(mechanism) => self.respond(mechanism)?,
            Stage::ScramSent => self.prove_password(challenge)?,
            Stage::ScramProved => self.verify_server(challenge)?,
            Stage::PasskeyNamed => {
                let challenge =
                    String::from_utf8(challenge.to_vec()).map_err(|_| SaslFailure::Aborted)?;
                self.ask_host(Stage::AskedPasskey, LoginStep::Passkey { challenge });
            }
            Stage::SecondFactorOpened => self.send_second_factor(),
            // the server explains a refused token first, and gives its verdict after this answer
            Stage::Responded(Mechanism::OauthBearer) => self.send_sasl(b"\x01"),
            _ => {}
        }
        Ok(())
    }

    /// Answer the server's invitation with whatever the mechanism opens with.
    fn respond(&mut self, mechanism: Mechanism) -> Result<(), SaslFailure> {
        let Some(credentials) = self.config.sasl.clone() else {
            return Err(SaslFailure::Aborted);
        };
        let payload = match &credentials {
            SaslCredentials::Password { username, password }
            | SaslCredentials::Scram { username, password } => {
                if mechanism == Mechanism::Scram {
                    return self.open_scram(username, password);
                }
                sasl::plain(username, password)
            }
            SaslCredentials::Bearer {
                token,
                kind,
                provider,
            } => {
                if mechanism == Mechanism::OauthBearer {
                    sasl::oauth_bearer(token, provider.as_deref())
                } else {
                    sasl::ircv3_bearer(token, *kind, provider.as_deref())
                }
            }
            SaslCredentials::Passkey { username } => {
                self.send_sasl(&sasl::passkey_opening(username));
                self.await_server(Stage::PasskeyNamed);
                return Ok(());
            }
            SaslCredentials::External | SaslCredentials::Anonymous => Vec::new(),
        };
        self.send_sasl(&payload);
        self.await_server(Stage::Responded(mechanism));
        Ok(())
    }

    fn open_scram(&mut self, username: &str, password: &Secret) -> Result<(), SaslFailure> {
        let random = self.random.as_mut().ok_or(SaslFailure::NoRandomness)?;
        let mut nonce = String::new();
        for byte in random.bytes::<24>() {
            // writing to a string always succeeds
            let _ = write!(nonce, "{byte:02x}");
        }
        let scram = Scram::new(username, password, &nonce);
        self.send_sasl(&scram.client_first());
        self.login.scram = Some(scram);
        self.await_server(Stage::ScramSent);
        Ok(())
    }

    /// Prove we know the password, over the salt and nonce the server just sent.
    fn prove_password(&mut self, challenge: &[u8]) -> Result<(), SaslFailure> {
        let scram = self.login.scram.as_mut().ok_or(SaslFailure::Aborted)?;
        let proof = scram.client_final(challenge)?;
        self.send_sasl(&proof);
        self.await_server(Stage::ScramProved);
        Ok(())
    }

    /// Check that the server knows the password too, so nobody else can pose as it.
    fn verify_server(&mut self, challenge: &[u8]) -> Result<(), SaslFailure> {
        let scram = self.login.scram.take().ok_or(SaslFailure::Aborted)?;
        scram.verify(challenge)?;
        self.await_server(Stage::Responded(Mechanism::Scram));
        // most servers wait for this empty answer, but one that can ask for a second factor goes
        // straight on and would take it for that factor
        if !self.caps.offers("draft/account-2fa") {
            self.send_sasl(&[]);
        }
        Ok(())
    }

    /// Pass on the host's answer to the question it was asked.
    pub(super) fn take_login_answer(&mut self, answer: LoginAnswer) {
        match (self.login.stage, answer) {
            (Stage::AskedPasskey | Stage::AskedSecondFactor, LoginAnswer::Cancel) => {
                self.send_line(&RawMessage::new("AUTHENTICATE", ["*"]));
                self.fail_login(SaslFailure::Aborted);
            }
            (Stage::AskedPasskey, LoginAnswer::Passkey { response }) => {
                self.send_sasl(response.as_bytes());
                self.await_server(Stage::Responded(Mechanism::Passkey));
            }
            (Stage::AskedSecondFactor, answer @ LoginAnswer::Code { .. }) => {
                self.login.second_factor = Some(answer);
                self.name_mechanism("TOTP", Stage::SecondFactorOpened);
            }
            (Stage::AskedSecondFactor, answer @ LoginAnswer::Bearer { .. }) => {
                self.login.second_factor = Some(answer);
                self.name_mechanism(Mechanism::Ircv3Bearer.name(), Stage::SecondFactorOpened);
            }
            _ => {}
        }
    }

    fn send_second_factor(&mut self) {
        let payload = match &self.login.second_factor {
            Some(LoginAnswer::Code { code }) => code.expose().as_bytes().to_vec(),
            Some(LoginAnswer::Bearer {
                token,
                kind,
                provider,
            }) => sasl::ircv3_bearer(token, *kind, provider.as_deref()),
            _ => return,
        };
        self.send_sasl(&payload);
        self.await_server(Stage::Responded(Mechanism::Plain));
    }

    fn send_sasl(&mut self, payload: &[u8]) {
        for line in sasl::encode_response(payload) {
            self.send_line(&RawMessage::new("AUTHENTICATE", [line]));
        }
    }

    /// `903`: the server is satisfied, so registration may go on.
    fn finish_login(&mut self) {
        match self.login.stage {
            _ if !self.login.in_flight() => {}
            Stage::Opened(Mechanism::Scram) | Stage::ScramSent | Stage::ScramProved => {
                self.fail_login(SaslFailure::ServerNotVerified);
            }
            _ => self.settle_login(),
        }
    }

    fn settle_login(&mut self) {
        self.login = Login {
            stage: Stage::Settled,
            ..Login::default()
        };
        self.timers.clear(&Deadline::Login);
        if self.phase == ConnectionPhase::Registered {
            self.enter_channels();
        } else {
            self.finish_negotiation_if_settled();
        }
    }

    fn refuse_login(&mut self, reason: SaslFailure) {
        if !self.login.in_flight() {
            return;
        }
        if self.login.stage == Stage::ScramSent && self.may_send_password() {
            self.name_mechanism(Mechanism::Plain.name(), Stage::Opened(Mechanism::Plain));
            return;
        }
        let refused_code = reason == SaslFailure::Rejected && self.login.second_factor.is_some();
        self.fail_login(if refused_code {
            SaslFailure::CodeRejected
        } else {
            reason
        });
    }

    /// An account from before the server spoke SCRAM has no keys for it, and the server refuses it
    /// before we prove anything. The password still opens it.
    fn may_send_password(&self) -> bool {
        matches!(self.config.sasl, Some(SaslCredentials::Password { .. }))
            && self.may_send_secrets()
            && (self.caps.value("sasl")).is_some_and(|offered| Mechanism::Plain.is_in(offered))
    }

    /// Say why we cannot log in, and end this connection before anything else happens on it.
    ///
    /// A server that offers no login now may offer one later, and every other reason needs the
    /// person to change something first.
    pub(super) fn fail_login(&mut self, reason: SaslFailure) {
        self.events.push_back(Event::SaslFailed { reason });
        self.abandon(if reason == SaslFailure::NotOffered {
            AfterLoss::Wait
        } else {
            AfterLoss::StayDown
        });
    }

    /// The server let a step of the login run out of time.
    pub(super) fn login_timed_out(&mut self) {
        if !self.link.listed && self.would_leak_server_password() {
            self.fail_login(SaslFailure::InsecureLink);
        } else {
            self.abandon(AfterLoss::Wait);
        }
    }

    pub(super) fn login_is_missing(&self) -> bool {
        self.wants_account() && self.login.stage != Stage::Settled
    }

    pub(super) fn forget_login(&mut self) {
        self.login = Login::default();
        self.timers.clear(&Deadline::Login);
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::client::Config;
    use crate::client::testing::{events, hears, sent};
    use crate::scram::server;
    use crate::timer::Now;
    use crate::{Command, SendOptions};

    const BURST: &str = "NICK me\r\nUSER me 0 * me\r\nCAP END\r\n";

    fn tick(client: &mut Client, monotonic_ms: u64) {
        client.tick(Now {
            monotonic_ms,
            unix_ms: 0,
        });
    }

    fn challenge(client: &mut Client, text: &str) {
        hears(
            client,
            &alloc::format!(":s AUTHENTICATE {}", STANDARD.encode(text)),
        );
    }

    /// The text of the one `AUTHENTICATE` line the client just sent.
    fn answered(client: &mut Client) -> String {
        let line = sent(client);
        let payload = line
            .strip_prefix("AUTHENTICATE ")
            .and_then(|rest| rest.strip_suffix("\r\n"))
            .unwrap_or_else(|| panic!("one AUTHENTICATE line, got: {line}"));
        String::from_utf8(STANDARD.decode(payload).expect("base64")).expect("utf8")
    }

    fn with(sasl: SaslCredentials) -> Config {
        let mut config = Config::new("me");
        config.sasl = Some(sasl);
        config
    }

    fn password() -> SaslCredentials {
        SaslCredentials::Password {
            username: "alice".into(),
            password: "hunter2".into(),
        }
    }

    fn scram() -> SaslCredentials {
        SaslCredentials::Scram {
            username: "alice".into(),
            password: "hunter2".into(),
        }
    }

    /// Connect to a server that offers these capabilities and acknowledges `sasl`.
    fn offered(config: Config, secure: bool, caps: &str) -> Client {
        let mut client = Client::new(config);
        client.seed_random([7; 32]);
        client.handle_connected(secure, client.clock());
        assert_eq!(sent(&mut client), "CAP LS 302\r\n");
        client.send(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        hears(&mut client, &alloc::format!(":s CAP * LS :{caps}"));
        if caps.contains("sasl") {
            hears(&mut client, ":s CAP * ACK :sasl");
            assert!(sent(&mut client).starts_with("CAP REQ sasl\r\n"));
        }
        client
    }

    /// The same, up to the server inviting the response.
    fn invited(config: Config, caps: &str) -> Client {
        let mut client = Client::new(config);
        client.seed_random([7; 32]);
        client.handle_connected(true, client.clock());
        hears(&mut client, &alloc::format!(":s CAP * LS :{caps}"));
        hears(&mut client, ":s CAP * ACK :sasl");
        sent(&mut client);
        events(&mut client);
        hears(&mut client, ":s AUTHENTICATE +");
        client
    }

    /// Check that nothing more leaves this client and that it stays down.
    fn assert_stopped(client: &mut Client, reason: SaslFailure) {
        assert_given_up(client, reason);
        assert_eq!(events(client), [] as [Event; 0]);
        client.reconnect_now();
        assert_eq!(events(client), [Event::ReconnectAfter { after_ms: 0 }]);
    }

    /// Check that nothing more leaves this client on this connection, and end it.
    fn assert_given_up(client: &mut Client, reason: SaslFailure) {
        let seen = events(client);
        assert!(
            seen.ends_with(&[Event::SaslFailed { reason }, Event::LinkDead]),
            "got: {seen:?}"
        );
        hears(client, ":s 001 me :Welcome");
        client.send(
            Command::Join {
                channel: "#late".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Send {
                id: 1,
                target: "#late".into(),
                text: "hello".into(),
                options: SendOptions::default(),
            },
            client.clock(),
        );
        let line = sent(client);
        for refused in ["JOIN", "PRIVMSG", "NICK", "CAP END"] {
            assert!(!line.contains(refused), "got: {line}");
        }
        events(client);
        client.handle_disconnected();
    }

    fn assert_comes_back(client: &mut Client) {
        assert!(matches!(
            events(client).as_slice(),
            [Event::ReconnectAfter { after_ms }] if *after_ms > 0
        ));
    }

    #[test]
    fn nothing_but_the_login_goes_out_before_the_login_succeeds() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        assert_eq!(answered(&mut client), "\0alice\0hunter2");
        client.send(
            Command::Join {
                channel: "#chat".into(),
                key: None,
            },
            client.clock(),
        );

        hears(&mut client, ":s 900 me me!u@h alice :You are now logged in");
        assert_eq!(sent(&mut client), "");
        hears(&mut client, ":s 903 me :ok");
        assert_eq!(sent(&mut client), BURST);
        assert_eq!(
            events(&mut client),
            [Event::LoggedIn {
                account: "alice".into()
            }]
        );
        assert_eq!(client.model().me.account.as_deref(), Some("alice"));

        hears(&mut client, ":s 001 me :Welcome");
        assert_eq!(sent(&mut client), "JOIN #chat\r\n");
    }

    #[test]
    fn without_a_login_registration_waits_for_nothing() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(false, client.clock());
        assert_eq!(
            sent(&mut client),
            "CAP LS 302\r\nNICK me\r\nUSER me 0 * me\r\n"
        );
        hears(&mut client, ":s CAP * LS :sasl=PLAIN");
        hears(&mut client, ":s CAP * ACK :sasl");
        assert_eq!(sent(&mut client), "CAP REQ sasl\r\nCAP END\r\n");
    }

    #[test]
    fn a_login_that_cannot_happen_stops_before_any_join() {
        let cases = [
            (password(), "sasl=EXTERNAL"),
            (scram(), "sasl=PLAIN,EXTERNAL"),
        ];
        for (credentials, caps) in cases {
            let mut client = offered(with(credentials), true, caps);
            assert_stopped(&mut client, SaslFailure::NoSharedMechanism);
        }
    }

    #[test]
    fn a_login_the_server_misses_for_a_while_is_tried_again() {
        let mut client = offered(with(password()), true, "multi-prefix");
        hears(&mut client, ":s CAP * ACK :multi-prefix");
        assert_given_up(&mut client, SaslFailure::NotOffered);
        assert_comes_back(&mut client);
    }

    #[test]
    fn a_refused_login_stops_before_any_join() {
        let cases = [
            (":s 902 me :Account locked", SaslFailure::Rejected),
            (":s 904 me :Failed", SaslFailure::Rejected),
            (":s 905 me :Too long", SaslFailure::TooLong),
            (":s 906 me :Aborted", SaslFailure::Aborted),
            (":s 907 me :Already", SaslFailure::AlreadyAuthenticated),
            (":s 908 me EXTERNAL :Only", SaslFailure::NoSharedMechanism),
            (":s 001 me :Welcome", SaslFailure::Unfinished),
            (
                ":s FAIL * ACCOUNT_REQUIRED_TO_CONNECT :Log in",
                SaslFailure::AccountRequired,
            ),
        ];
        for (verdict, reason) in cases {
            let mut client = invited(with(password()), "sasl=PLAIN");
            client.send(
                Command::Join {
                    channel: "#held".into(),
                    key: None,
                },
                client.clock(),
            );
            hears(&mut client, verdict);
            assert_stopped(&mut client, reason);
        }
    }

    #[test]
    fn a_server_without_capabilities_has_no_login() {
        let mut client = Client::new(with(password()));
        client.handle_connected(true, client.clock());
        hears(&mut client, ":s 421 * CAP :Unknown command");
        assert_given_up(&mut client, SaslFailure::NotOffered);
        assert_comes_back(&mut client);
    }

    #[test]
    fn a_silent_server_is_tried_again() {
        let mut silent = Client::new(with(password()));
        silent.handle_connected(true, silent.clock());
        for mut client in [silent, invited(with(password()), "sasl=PLAIN")] {
            tick(&mut client, 0);
            tick(&mut client, LOGIN_STEP_MS);
            assert_eq!(events(&mut client), [Event::LinkDead]);
            hears(&mut client, ":s 903 me :ok");
            assert!(!sent(&mut client).contains("NICK"));
            client.handle_disconnected();
            assert_comes_back(&mut client);
        }
    }

    #[test]
    fn a_server_that_wants_an_account_stops_a_guest() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        sent(&mut client);
        hears(
            &mut client,
            ":s FAIL * ACCOUNT_REQUIRED_TO_CONNECT :You must log in",
        );
        assert_stopped(&mut client, SaslFailure::AccountRequired);
    }

    #[test]
    fn a_wrong_server_password_stops() {
        let mut config = Config::new("me");
        config.password = Some("wrong".into());
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        assert!(sent(&mut client).contains("PASS wrong\r\nNICK me\r\n"));
        hears(&mut client, ":s 464 me :Password incorrect");
        assert_stopped(&mut client, SaslFailure::ServerPasswordRejected);
    }

    #[test]
    fn no_password_crosses_a_link_in_the_clear() {
        let bearer = SaslCredentials::Bearer {
            token: "tok".into(),
            kind: TokenKind::Jwt,
            provider: None,
        };
        for credentials in [password(), bearer] {
            let mut client = offered(with(credentials), false, "sasl=PLAIN,IRCV3BEARER");
            assert_stopped(&mut client, SaslFailure::InsecureLink);
        }

        let mut config = Config::new("me");
        config.password = Some("hunter2".into());
        let mut client = offered(config, false, "multi-prefix");
        hears(&mut client, ":s CAP * ACK :multi-prefix");
        assert!(!sent(&mut client).contains("PASS"));
        assert_stopped(&mut client, SaslFailure::InsecureLink);
    }

    #[test]
    fn no_answer_to_a_login_step_crosses_a_link_in_the_clear() {
        let mut client = offered(with(SaslCredentials::Anonymous), false, "sasl=ANONYMOUS");
        hears(&mut client, ":s AUTHENTICATE +");
        hears(&mut client, ":s AUTHENTICATE 2FA-REQUIRED");
        assert_stopped(&mut client, SaslFailure::InsecureLink);

        let passkey = SaslCredentials::Passkey {
            username: "alice".into(),
        };
        let mut client = offered(with(passkey), false, "sasl=DRAFT-WEBAUTHN-BIO");
        hears(&mut client, ":s AUTHENTICATE +");
        challenge(&mut client, "{}");
        assert_stopped(&mut client, SaslFailure::InsecureLink);
    }

    #[test]
    fn an_account_without_scram_keys_logs_in_with_the_password() {
        let caps = "sasl=SCRAM-SHA-256,PLAIN";
        let mut client = invited(with(password()), caps);
        sent(&mut client);
        hears(&mut client, ":s 904 me :Failed");
        assert_eq!(sent(&mut client), "AUTHENTICATE PLAIN\r\n");
        hears(&mut client, ":s AUTHENTICATE +");
        assert_eq!(answered(&mut client), "\0alice\0hunter2");
        hears(&mut client, ":s 904 me :Failed");
        assert_stopped(&mut client, SaslFailure::Rejected);

        let mut client = invited(with(scram()), caps);
        hears(&mut client, ":s 904 me :Failed");
        assert_stopped(&mut client, SaslFailure::Rejected);

        let mut client = offered(with(password()), false, caps);
        hears(&mut client, ":s AUTHENTICATE +");
        hears(&mut client, ":s 904 me :Failed");
        assert_stopped(&mut client, SaslFailure::Rejected);
    }

    #[test]
    fn a_wrong_password_never_follows_its_proof() {
        let mut client = invited(with(password()), "sasl=SCRAM-SHA-256,PLAIN");
        let opening = answered(&mut client);
        challenge(&mut client, &server::first(&opening));
        sent(&mut client);
        hears(&mut client, ":s 904 me :Failed");
        assert_eq!(sent(&mut client), "");
        assert_stopped(&mut client, SaslFailure::Rejected);
    }

    #[test]
    fn a_proof_the_server_refuses_is_a_wrong_password() {
        let mut client = invited(with(password()), "sasl=SCRAM-SHA-256");
        let opening = answered(&mut client);
        challenge(&mut client, &server::first(&opening));
        challenge(&mut client, "e=invalid-proof");
        assert_stopped(&mut client, SaslFailure::Rejected);
    }

    #[test]
    fn a_server_the_person_trusts_gets_the_password_in_the_clear() {
        let mut config = with(password());
        config.password = Some("server".into());
        config.allow_insecure_login = true;
        let mut client = Client::new(config);
        client.handle_connected(false, client.clock());
        hears(&mut client, ":s CAP * LS :sasl=PLAIN");
        hears(&mut client, ":s CAP * ACK :sasl");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE +");
        assert_eq!(answered(&mut client), "\0alice\0hunter2");
        hears(&mut client, ":s 903 me :ok");
        assert_eq!(sent(&mut client), alloc::format!("PASS server\r\n{BURST}"));
    }

    #[test]
    fn a_server_that_asks_for_tls_ends_a_plaintext_connection() {
        let mut trusting = with(password());
        trusting.allow_insecure_login = true;
        for config in [with(password()), trusting] {
            let mut client = Client::new(config);
            client.handle_connected(false, client.clock());
            sent(&mut client);
            hears(
                &mut client,
                ":s CAP * LS * :sasl=PLAIN sts=port=6697,duration=60",
            );
            hears(&mut client, ":s CAP * LS :multi-prefix");
            assert_eq!(sent(&mut client), "");
            assert_eq!(
                events(&mut client),
                [
                    Event::StsPolicy {
                        port: Some(6697),
                        duration_s: None
                    },
                    Event::LinkDead
                ]
            );
            for _ in 0..2 {
                client.handle_disconnected();
                assert_comes_back(&mut client);
            }
        }
    }

    #[test]
    fn a_policy_holds_no_longer_than_every_host_can_count() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        hears(
            &mut client,
            ":s CAP * LS :sts=duration=18446744073709551615",
        );
        assert_eq!(
            events(&mut client),
            [Event::StsPolicy {
                port: None,
                duration_s: Some(u32::MAX)
            }]
        );
    }

    #[test]
    fn a_policy_over_tls_only_says_how_long_it_holds() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        sent(&mut client);
        hears(&mut client, ":s CAP * LS :sts=port=6697,duration=60");
        assert_eq!(
            events(&mut client),
            [Event::StsPolicy {
                port: None,
                duration_s: Some(60)
            }]
        );
        assert_eq!(sent(&mut client), "CAP END\r\n", "sts is never requested");
    }

    #[test]
    fn a_policy_that_makes_no_sense_changes_nothing() {
        for policy in ["sts=port=0", "sts=port=99999", "sts=duration=60", "sts"] {
            let mut client = Client::new(Config::new("me"));
            client.handle_connected(false, client.clock());
            sent(&mut client);
            hears(&mut client, &alloc::format!(":s CAP * LS :{policy}"));
            assert_eq!(events(&mut client), [] as [Event; 0]);
            assert_eq!(sent(&mut client), "CAP END\r\n");
        }
    }

    #[test]
    fn scram_takes_a_new_nonce_for_every_attempt() {
        let mut client = invited(with(password()), "sasl=SCRAM-SHA-256,PLAIN");
        let first = answered(&mut client);
        let nonce = first
            .strip_prefix("n,,n=alice,r=")
            .expect("the first message");
        assert_eq!(nonce.len(), 48, "every random byte reaches the server");

        client.handle_disconnected();
        client.seed_random([7; 32]);
        client.handle_connected(true, client.clock());
        hears(&mut client, ":s CAP * LS :sasl=SCRAM-SHA-256,PLAIN");
        hears(&mut client, ":s CAP * ACK :sasl");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE +");
        assert_ne!(answered(&mut client), first);
    }

    #[test]
    fn scram_runs_until_the_server_proves_itself() {
        let mut client = invited(with(password()), "sasl=SCRAM-SHA-256,PLAIN");
        let opening = answered(&mut client);
        challenge(&mut client, &server::first(&opening));
        let proof = answered(&mut client);
        challenge(&mut client, &server::last("hunter2", &opening, &proof));
        assert_eq!(sent(&mut client), "AUTHENTICATE +\r\n");
        hears(&mut client, ":s 903 me :ok");
        assert_eq!(sent(&mut client), BURST);
    }

    #[test]
    fn a_server_that_cannot_prove_itself_gets_nothing_more() {
        let caps = "sasl=SCRAM-SHA-256";
        let mut client = invited(with(password()), caps);
        let opening = answered(&mut client);
        challenge(&mut client, &server::first(&opening));
        let proof = answered(&mut client);
        challenge(&mut client, &server::last("guess", &opening, &proof));
        assert_stopped(&mut client, SaslFailure::ServerNotVerified);

        let mut client = invited(with(password()), caps);
        hears(&mut client, ":s 903 me :trust me");
        sent(&mut client);
        assert_stopped(&mut client, SaslFailure::ServerNotVerified);
    }

    #[test]
    fn a_count_that_gives_the_password_away_stops_the_login() {
        let mut client = invited(with(password()), "sasl=SCRAM-SHA-256");
        let opening = answered(&mut client);
        let weak = server::first(&opening).replace("i=4096", "i=1");
        challenge(&mut client, &weak);
        assert_eq!(sent(&mut client), "");
        assert_stopped(&mut client, SaslFailure::ServerNotVerified);
    }

    #[test]
    fn scram_without_randomness_stops() {
        let mut client = Client::new(with(password()));
        client.handle_connected(true, client.clock());
        hears(&mut client, ":s CAP * LS :sasl=SCRAM-SHA-256,PLAIN");
        hears(&mut client, ":s CAP * ACK :sasl");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE +");
        assert_stopped(&mut client, SaslFailure::NoRandomness);
    }

    #[test]
    fn a_second_factor_is_asked_for_and_passed_on() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE 2FA-REQUIRED");
        assert_eq!(
            events(&mut client),
            [Event::LoginStep {
                step: LoginStep::Totp
            }]
        );
        tick(&mut client, 0);
        tick(&mut client, LOGIN_STEP_MS);
        assert_eq!(events(&mut client), [] as [Event; 0], "a person takes time");
        sent(&mut client);

        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Code {
                    code: "123456".into(),
                },
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "AUTHENTICATE TOTP\r\n");
        hears(&mut client, ":s AUTHENTICATE +");
        assert_eq!(answered(&mut client), "123456");
        hears(&mut client, ":s 903 me :ok");
        assert_eq!(sent(&mut client), BURST);
    }

    #[test]
    fn a_wrong_code_is_told_apart_from_a_wrong_password() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        hears(&mut client, ":s AUTHENTICATE 2FA-REQUIRED");
        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Code {
                    code: "000000".into(),
                },
            },
            client.clock(),
        );
        hears(&mut client, ":s AUTHENTICATE +");
        hears(&mut client, ":s 904 me :Failed");
        assert_stopped(&mut client, SaslFailure::CodeRejected);
    }

    #[test]
    fn a_linked_login_can_be_the_second_factor() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE 2FA-REQUIRED");
        assert_eq!(client.state().login_step, Some(LoginStep::Totp));
        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Bearer {
                    token: "tok".into(),
                    kind: TokenKind::Opaque,
                    provider: Some("github".into()),
                },
            },
            client.clock(),
        );
        assert_eq!(client.state().login_step, None);
        assert_eq!(sent(&mut client), "AUTHENTICATE IRCV3BEARER\r\n");
        hears(&mut client, ":s AUTHENTICATE +");
        assert_eq!(answered(&mut client), "github\0opaque\0tok");
    }

    #[test]
    fn giving_up_on_the_second_factor_stops() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        sent(&mut client);
        hears(&mut client, ":s AUTHENTICATE 2FA-REQUIRED");
        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Cancel,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "AUTHENTICATE *\r\n");
        assert_stopped(&mut client, SaslFailure::Aborted);
    }

    #[test]
    fn a_passkey_challenge_goes_to_the_host_whole() {
        let mut client = invited(
            with(SaslCredentials::Passkey {
                username: "alice".into(),
            }),
            "sasl=PLAIN,DRAFT-WEBAUTHN-BIO",
        );
        assert_eq!(answered(&mut client), "{\"username\":\"alice\"}");

        let json = alloc::format!("{{\"challenge\":\"{}\"}}", "x".repeat(400));
        let encoded = STANDARD.encode(&json);
        let (head, tail) = encoded.split_at(400);
        hears(&mut client, &alloc::format!(":s AUTHENTICATE {head}"));
        assert_eq!(events(&mut client), [] as [Event; 0]);
        hears(&mut client, &alloc::format!(":s AUTHENTICATE {tail}"));
        assert_eq!(
            events(&mut client),
            [Event::LoginStep {
                step: LoginStep::Passkey { challenge: json }
            }]
        );

        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Passkey {
                    response: "{\"signature\":\"s\"}".into(),
                },
            },
            client.clock(),
        );
        assert_eq!(answered(&mut client), "{\"signature\":\"s\"}");
        hears(&mut client, ":s 903 me :ok");
        assert_eq!(sent(&mut client), BURST);
    }

    #[test]
    fn a_challenge_without_an_end_is_cut_off() {
        let mut client = invited(
            with(SaslCredentials::Passkey {
                username: "alice".into(),
            }),
            "sasl=DRAFT-WEBAUTHN-BIO",
        );
        for _ in 0..=MAX_CHALLENGE / CHUNK {
            hears(
                &mut client,
                &alloc::format!(":s AUTHENTICATE {}", "A".repeat(CHUNK)),
            );
        }
        sent(&mut client);
        assert_stopped(&mut client, SaslFailure::Aborted);
    }

    #[test]
    fn a_refused_oauth_token_lets_the_server_give_its_verdict() {
        let mut client = invited(
            with(SaslCredentials::Bearer {
                token: "tok".into(),
                kind: TokenKind::Oauth2,
                provider: None,
            }),
            "sasl=OAUTHBEARER",
        );
        assert_eq!(answered(&mut client), "n,,\u{1}auth=Bearer tok\u{1}\u{1}");
        challenge(&mut client, "{\"status\":\"invalid_token\"}");
        assert_eq!(answered(&mut client), "\u{1}");
        hears(&mut client, ":s 904 me :Failed");
        assert_stopped(&mut client, SaslFailure::Rejected);
    }

    #[test]
    fn a_certificate_or_a_guest_login_sends_an_empty_answer() {
        for (credentials, name) in [
            (SaslCredentials::External, "EXTERNAL"),
            (SaslCredentials::Anonymous, "ANONYMOUS"),
        ] {
            let mut client = offered(with(credentials), false, &alloc::format!("sasl={name}"));
            hears(&mut client, ":s AUTHENTICATE +");
            assert_eq!(sent(&mut client), "AUTHENTICATE +\r\n");
            hears(&mut client, ":s 903 me :ok");
            assert_eq!(sent(&mut client), BURST);
        }
    }

    #[test]
    fn an_answer_nobody_asked_for_sends_nothing() {
        let mut client = invited(with(password()), "sasl=PLAIN");
        sent(&mut client);
        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Code {
                    code: "123456".into(),
                },
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "");
    }

    #[test]
    fn no_secret_shows_up_in_a_log() {
        let mut config = with(SaslCredentials::Password {
            username: "alice".into(),
            password: "hunter2".into(),
        });
        config.password = Some("swordfish".into());
        let mut client = Client::new(config.clone());
        client.handle_connected(true, client.clock());
        client.send(
            Command::Join {
                channel: "#staff".into(),
                key: Some("opensesame".into()),
            },
            client.clock(),
        );
        client.send(
            Command::AnswerLogin {
                answer: LoginAnswer::Code {
                    code: "123456".into(),
                },
            },
            client.clock(),
        );
        let rendered = alloc::format!("{config:?} {client:?}");
        for secret in ["hunter2", "swordfish", "opensesame", "123456"] {
            assert!(!rendered.contains(secret), "got: {rendered}");
        }
    }

    #[test]
    fn a_refused_password_stays_out_of_the_report() {
        let mut config = Config::new("me");
        config.password = Some("sword\r\nfish".into());
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        assert_eq!(
            events(&mut client),
            [Event::LineRefused {
                command: "PASS".into()
            }]
        );
    }
}
