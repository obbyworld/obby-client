//! Looking after the account: registering it, recovering it, and its second factors.

use alloc::string::{String, ToString};
use obby_proto::Message;

use super::{Client, Event};
use crate::command::Command;
use crate::sasl;
use crate::secret::Secret;

pub(super) const REGISTRATION: &str = "draft/account-registration";

/// An account to register before the server lets us in.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Registration {
    /// The account's name, or nothing for the nick.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub account: Option<String>,
    /// Where the server sends codes, which some servers ask for.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub email: Option<String>,
    /// The new account's password.
    pub password: Secret,
}

/// A step the server confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum AccountUpdate {
    /// The account exists.
    ///
    /// The host keeps the password. It calls [`Client::update_config`] with the login of this
    /// account and without `register`, so the next connection logs in.
    Registered {
        /// Its name.
        account: String,
    },
    /// The account waits for the code the server sent. Answer with [`Command::Verify`].
    VerificationRequired {
        /// Its name.
        account: String,
    },
    /// The code was right, so the account exists. The host does the same as after
    /// [`AccountUpdate::Registered`].
    Verified {
        /// The account's name.
        account: String,
    },
    /// A recovery code is on its way. Answer with [`Command::ConfirmRecovery`].
    RecoveryCodeSent {
        /// The account's name.
        account: String,
    },
    /// The recovery code was right, so [`Command::SetPassword`] works now.
    RecoveryVerified {
        /// The account's name.
        account: String,
    },
    /// The account has the new password. The host calls [`Client::update_config`] with it, so the
    /// next connection logs in.
    PasswordChanged,
}

/// A kind of second factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum TwoFactorKind {
    /// A code from an authenticator app.
    Totp,
    /// A passkey or a security key.
    Passkey,
    /// A login at another provider.
    Provider,
    /// A TLS client certificate.
    Certificate,
}

impl TwoFactorKind {
    const ALL: [Self; 4] = [Self::Totp, Self::Passkey, Self::Provider, Self::Certificate];

    fn wire(self) -> &'static str {
        match self {
            Self::Totp => "totp",
            Self::Passkey => "webauthn",
            Self::Provider => "oauth",
            Self::Certificate => "external",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.wire().eq_ignore_ascii_case(name))
    }
}

/// Something to do with the account's second factors.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum TwoFactorRequest {
    /// Ask whether a login needs a second factor.
    Status,
    /// Ask for the second factors the account has.
    List,
    /// Start adding an authenticator app. The secret comes in a [`TwoFactorUpdate::Challenge`].
    EnrolTotp,
    /// Finish adding an authenticator app.
    ConfirmTotp {
        /// A name for it, without spaces.
        name: String,
        /// The code it shows.
        code: Secret,
    },
    /// Start adding a passkey. What to sign comes in a [`TwoFactorUpdate::Challenge`].
    EnrolPasskey,
    /// Finish adding a passkey.
    ConfirmPasskey {
        /// A name for it, without spaces.
        name: String,
        /// JSON with `clientDataJSON` and `attestationObject`.
        response: String,
    },
    /// Add a login at another provider.
    LinkProvider {
        /// The provider's name on this server.
        provider: String,
        /// A name for it, without spaces.
        name: String,
        /// A token from the provider.
        token: Secret,
    },
    /// Add a TLS client certificate.
    AddCertificate {
        /// A name for it, without spaces.
        name: String,
        /// Its SHA-256 fingerprint, in hexadecimal.
        fingerprint: String,
    },
    /// Remove a second factor.
    Remove {
        /// Which one, from [`TwoFactorUpdate::Credential`].
        id: String,
    },
    /// Ask for a second factor at every login from now on.
    Enable,
    /// Stop asking for a second factor.
    Disable {
        /// The kind of factor the proof is from.
        kind: TwoFactorKind,
        /// A code, or a certificate's fingerprint.
        proof: Secret,
    },
}

/// What the server said about the account's second factors.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum TwoFactorUpdate {
    /// Whether a login needs a second factor.
    Status {
        /// True when it does.
        enabled: bool,
    },
    /// One second factor the account has.
    Credential {
        /// What to remove it by.
        id: String,
        /// What it is.
        kind: TwoFactorKind,
        /// The name the person gave it.
        name: String,
        /// When it was added, as the server wrote it.
        added: String,
    },
    /// The account has no second factor.
    NoCredentials,
    /// What a new factor starts from.
    Challenge {
        /// What is being added.
        kind: TwoFactorKind,
        /// JSON. For an authenticator app it holds the `secret` and the `uri` to show as a code to
        /// scan, for a passkey the options its API takes.
        data: Secret,
    },
    /// The account has a new second factor.
    Added {
        /// What to remove it by.
        id: String,
        /// What it is.
        kind: TwoFactorKind,
    },
    /// This login at another provider was linked before.
    AlreadyLinked {
        /// The provider's name.
        provider: String,
    },
    /// A second factor is gone.
    Removed {
        /// Which one.
        id: String,
    },
}

/// What we remember between asking for something and hearing the answer.
#[derive(Debug, Default)]
pub(super) struct AccountRequests {
    /// The account that waits for its code. It outlives the connection, because a person leaves the
    /// app to read their mail.
    unverified: Option<String>,
    linking: Option<Link>,
}

#[derive(Debug)]
struct Link {
    provider: String,
    name: String,
    token: Secret,
}

pub(super) fn two_factor_line(request: &TwoFactorRequest) -> Message {
    let line = |params: &[&str]| Message::new("2FA", params.iter().copied());
    match request {
        TwoFactorRequest::Status => line(&["STATUS"]),
        TwoFactorRequest::List => line(&["LIST"]),
        TwoFactorRequest::EnrolTotp => line(&["CHALLENGE", "totp"]),
        TwoFactorRequest::EnrolPasskey => line(&["CHALLENGE", "webauthn"]),
        TwoFactorRequest::ConfirmTotp { name, code } => line(&["ADD", "totp", name, code.expose()]),
        TwoFactorRequest::ConfirmPasskey { name, response } => {
            line(&["ADD", "webauthn", name, &sasl::encode(response.as_bytes())])
        }
        TwoFactorRequest::LinkProvider { provider, .. } => line(&["CHALLENGE", "oauth", provider]),
        TwoFactorRequest::AddCertificate { name, fingerprint } => {
            line(&["ADD", "external", name, fingerprint])
        }
        TwoFactorRequest::Remove { id } => line(&["REMOVE", id]),
        TwoFactorRequest::Enable => line(&["ENABLE"]),
        TwoFactorRequest::Disable { kind, proof } => {
            line(&["DISABLE", kind.wire(), proof.expose()])
        }
    }
}

impl Client {
    /// True when the server takes a new account before it lets us in.
    pub(super) fn registers_before_welcome(&self) -> bool {
        self.caps
            .value(REGISTRATION)
            .is_some_and(|value| value.split(',').any(|key| key == "before-connect"))
    }

    pub(super) fn offers_registration(&self) -> bool {
        self.caps.has(REGISTRATION)
    }

    /// Send the registration the settings ask for, or ask for the code when the server knows the
    /// account from an earlier connection.
    pub(super) fn register_from_config(&mut self) {
        let Some(registration) = self.config.register.clone() else {
            return;
        };
        let account = registration.account.as_deref().unwrap_or(self.nick());
        if let Some(unverified) = &self.account.unverified
            && unverified.eq_ignore_ascii_case(account)
        {
            let account = unverified.clone();
            self.account_update(AccountUpdate::VerificationRequired { account });
            return;
        }
        self.command(Command::Register { registration }, self.clock());
    }

    pub(super) fn waits_for_code(&self) -> bool {
        self.account.unverified.is_some()
    }

    /// Forget what only the connection that asked can answer.
    pub(super) fn forget_account_requests(&mut self) {
        self.account.linking = None;
    }

    pub(super) fn registration_line(&self, registration: &Registration) -> Message {
        // some servers read a `*` as the nick and others as a name, so we always name the account
        let account = registration.account.as_deref().unwrap_or(self.nick());
        let email = registration.email.as_deref().unwrap_or("*");
        Message::new("REGISTER", [account, email, registration.password.expose()])
    }

    /// Keep the token of a provider until the server is ready for it.
    pub(super) fn remember_provider(&mut self, request: TwoFactorRequest) {
        if let TwoFactorRequest::LinkProvider {
            provider,
            name,
            token,
        } = request
        {
            self.account.linking = Some(Link {
                provider,
                name,
                token,
            });
        }
    }

    /// The server is ready for the provider's token, so send it in pieces and name the link.
    fn send_provider_token(&mut self, provider: &str) -> bool {
        let Some(link) = self
            .account
            .linking
            .take_if(|link| link.provider.eq_ignore_ascii_case(provider))
        else {
            return false;
        };
        for piece in sasl::chunks(link.token.expose()) {
            self.send_line(&Message::new("2FA", ["TOKEN", &piece]));
        }
        self.send_line(&Message::new("2FA", ["ADD", "oauth", &link.name]));
        true
    }

    /// Handle what a server says about an account. False when the host has to read the line itself.
    pub(super) fn handle_account_reply(&mut self, message: &Message) -> bool {
        let param = |index: usize| message.param(index).unwrap_or_default();
        match message.command.to_ascii_uppercase().as_str() {
            "REGISTER" => match param(0) {
                "SUCCESS" => self.account_exists(AccountUpdate::Registered {
                    account: param(1).to_string(),
                }),
                "VERIFICATION_REQUIRED" => {
                    let account = param(1).to_string();
                    self.account.unverified = Some(account.clone());
                    self.await_the_person();
                    self.account_update(AccountUpdate::VerificationRequired { account })
                }
                _ => false,
            },
            "VERIFY" if param(0) == "SUCCESS" => self.account_exists(AccountUpdate::Verified {
                account: param(1).to_string(),
            }),
            "2FA" => self.handle_two_factor_result(message),
            "NOTE" => match param(0) {
                "RECOVER" | "SETPASS" => self.handle_recovery_note(message),
                "2FA" => self.handle_two_factor_note(message),
                _ => false,
            },
            "FAIL" => {
                self.forget_refused_request(param(0));
                false
            }
            _ => false,
        }
    }

    fn account_update(&mut self, update: AccountUpdate) -> bool {
        self.events.push_back(Event::Account { update });
        true
    }

    /// Tell the host, and let a waiting connection go on.
    fn account_exists(&mut self, update: AccountUpdate) -> bool {
        self.account.unverified = None;
        self.account_update(update);
        self.registration_is_through();
        true
    }

    fn handle_recovery_note(&mut self, message: &Message) -> bool {
        let account = message.param(2).unwrap_or_default().to_string();
        match (message.param(0), message.param(1)) {
            (Some("RECOVER"), Some("CODE_SENT")) => {
                self.account_update(AccountUpdate::RecoveryCodeSent { account })
            }
            (Some("RECOVER"), Some("VERIFIED")) => {
                self.account_update(AccountUpdate::RecoveryVerified { account })
            }
            (Some("SETPASS"), Some("SUCCESS")) => {
                self.account_update(AccountUpdate::PasswordChanged)
            }
            _ => false,
        }
    }

    fn two_factor_update(&mut self, update: TwoFactorUpdate) -> bool {
        self.events.push_back(Event::TwoFactor { update });
        true
    }

    fn handle_two_factor_result(&mut self, message: &Message) -> bool {
        let param = |index: usize| message.param(index).unwrap_or_default();
        let update = match (param(0), param(1)) {
            ("ADD", "SUCCESS") => {
                TwoFactorKind::parse(param(2)).map(|kind| TwoFactorUpdate::Added {
                    id: param(3).to_string(),
                    kind,
                })
            }
            ("ADD", "ALREADY_LINKED") => Some(TwoFactorUpdate::AlreadyLinked {
                provider: param(3).to_string(),
            }),
            ("REMOVE", "SUCCESS") => Some(TwoFactorUpdate::Removed {
                id: param(2).to_string(),
            }),
            ("ENABLE", "SUCCESS") => Some(TwoFactorUpdate::Status { enabled: true }),
            ("DISABLE", "SUCCESS") => Some(TwoFactorUpdate::Status { enabled: false }),
            _ => None,
        };
        update.is_some_and(|update| self.two_factor_update(update))
    }

    fn handle_two_factor_note(&mut self, message: &Message) -> bool {
        let param = |index: usize| message.param(index).unwrap_or_default();
        let update = match param(1) {
            "ENABLED" => Some(TwoFactorUpdate::Status { enabled: true }),
            "DISABLED" => Some(TwoFactorUpdate::Status { enabled: false }),
            "NO_CREDENTIALS" => Some(TwoFactorUpdate::NoCredentials),
            "CREDENTIAL" => {
                TwoFactorKind::parse(param(3)).map(|kind| TwoFactorUpdate::Credential {
                    id: param(2).to_string(),
                    kind,
                    name: param(4).to_string(),
                    added: param(5).to_string(),
                })
            }
            "REGISTRATION_CHALLENGE" => match TwoFactorKind::parse(param(2)) {
                Some(TwoFactorKind::Provider) => return self.send_provider_token(param(3)),
                Some(kind) => sasl::decode_challenge(param(3))
                    .and_then(|data| String::from_utf8(data).ok())
                    .map(|data| TwoFactorUpdate::Challenge {
                        kind,
                        data: data.into(),
                    }),
                None => None,
            },
            _ => None,
        };
        update.is_some_and(|update| self.two_factor_update(update))
    }

    /// A refused request leaves nothing behind that a later answer could be mistaken for.
    fn forget_refused_request(&mut self, command: &str) {
        match command {
            "REGISTER" | "VERIFY" => self.await_the_person(),
            "2FA" => self.account.linking = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::super::testing::{events, hears, negotiate, negotiated, sent, welcomed};
    use super::super::{Config, Refusal};
    use super::*;
    use crate::sasl::{Credentials, SaslFailure};

    const EARLY: &str = "draft/account-registration=before-connect,email-required";
    const LATE: &str = "draft/account-registration";
    const TWO_FACTOR: &str = "draft/account-2fa=totp,webauthn,oauth";

    fn account(name: Option<&str>, email: Option<&str>) -> Registration {
        Registration {
            account: name.map(Into::into),
            email: email.map(Into::into),
            password: "hunter2hunter2".into(),
        }
    }

    fn registering() -> Config {
        let mut config = Config::new("me");
        config.register = Some(account(Some("alice"), Some("alice@example.org")));
        config
    }

    fn accounts(client: &mut Client) -> Vec<AccountUpdate> {
        events(client)
            .into_iter()
            .filter_map(|event| match event {
                Event::Account { update } => Some(update),
                _ => None,
            })
            .collect()
    }

    fn factors(client: &mut Client) -> Vec<TwoFactorUpdate> {
        events(client)
            .into_iter()
            .filter_map(|event| match event {
                Event::TwoFactor { update } => Some(update),
                _ => None,
            })
            .collect()
    }

    fn refusal(client: &mut Client) -> Option<Refusal> {
        events(client).into_iter().find_map(|event| match event {
            Event::CommandRefused { reason, .. } => Some(reason),
            _ => None,
        })
    }

    #[test]
    fn a_new_account_holds_the_welcome_back_until_it_exists() {
        let mut client = negotiated(registering(), true, EARLY);
        client.command(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "NICK me\r\nUSER me 0 * me\r\n\
             REGISTER alice alice@example.org hunter2hunter2\r\n"
        );

        hears(&mut client, ":s REGISTER SUCCESS alice :Account created");
        assert_eq!(sent(&mut client), "CAP END\r\n");
        assert_eq!(
            accounts(&mut client),
            [AccountUpdate::Registered {
                account: "alice".into()
            }]
        );
        hears(&mut client, ":s 001 me :Welcome");
        assert_eq!(sent(&mut client), "JOIN #held\r\n");
    }

    #[test]
    fn a_new_account_logs_in_once_the_host_puts_it_in_the_settings() {
        let mut client = negotiated(registering(), true, EARLY);
        hears(&mut client, ":s REGISTER SUCCESS alice :Account created");
        let mut config = Config::new("me");
        config.sasl = Some(Credentials::Password {
            username: "alice".into(),
            password: "hunter2hunter2".into(),
        });
        client.update_config(config);
        client.handle_disconnected();

        negotiate(&mut client, true, "sasl=PLAIN draft/account-registration");
        assert_eq!(sent(&mut client), "AUTHENTICATE PLAIN\r\n");
    }

    #[test]
    fn an_account_that_needs_a_code_waits_for_the_person_without_a_deadline() {
        let mut client = negotiated(registering(), true, EARLY);
        sent(&mut client);
        hears(
            &mut client,
            ":s REGISTER VERIFICATION_REQUIRED alice :Check your mail",
        );
        assert_eq!(
            accounts(&mut client),
            [AccountUpdate::VerificationRequired {
                account: "alice".into()
            }]
        );
        assert!(!client.timers.is_set(&crate::timer::Deadline::Login));

        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "123456".into(),
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "VERIFY alice 123456\r\n");
        hears(&mut client, ":s VERIFY SUCCESS alice :Welcome");
        assert_eq!(sent(&mut client), "CAP END\r\n");
    }

    #[test]
    fn an_account_that_waits_for_its_code_is_registered_once() {
        let mut client = negotiated(registering(), true, EARLY);
        hears(
            &mut client,
            ":s REGISTER VERIFICATION_REQUIRED alice :Check your mail",
        );
        client.handle_disconnected();
        events(&mut client);

        negotiate(&mut client, true, EARLY);
        assert_eq!(sent(&mut client), "NICK me\r\nUSER me 0 * me\r\n");
        assert_eq!(
            accounts(&mut client),
            [AccountUpdate::VerificationRequired {
                account: "alice".into()
            }]
        );
        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "123456".into(),
            },
            client.clock(),
        );
        hears(&mut client, ":s VERIFY SUCCESS alice :Welcome");
        assert!(sent(&mut client).ends_with("CAP END\r\n"));
    }

    #[test]
    fn a_refused_account_keeps_the_connection_waiting_for_better_values() {
        let mut client = negotiated(registering(), true, EARLY);
        sent(&mut client);
        hears(
            &mut client,
            ":s FAIL REGISTER ACCOUNT_EXISTS alice :Already taken",
        );
        assert_eq!(sent(&mut client), "");
        assert!(events(&mut client).iter().any(
            |event| matches!(event, Event::ServerReply { code, .. } if code == "ACCOUNT_EXISTS")
        ));

        client.command(
            Command::Register {
                registration: account(Some("alice2"), None),
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "REGISTER alice2 * hunter2hunter2\r\n");
        hears(&mut client, ":s REGISTER SUCCESS alice2 :Account created");
        assert_eq!(sent(&mut client), "CAP END\r\n");
    }

    #[test]
    fn a_late_registration_goes_first_and_our_channels_wait_for_it() {
        let mut client = negotiated(registering(), true, LATE);
        client.command(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "NICK me\r\nUSER me 0 * me\r\nCAP END\r\n"
        );
        hears(&mut client, ":s 001 me :Welcome");
        client.command(
            Command::Join {
                channel: "#later".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "REGISTER alice alice@example.org hunter2hunter2\r\n"
        );

        hears(
            &mut client,
            ":s REGISTER VERIFICATION_REQUIRED alice :Check your mail",
        );
        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "000000".into(),
            },
            client.clock(),
        );
        hears(&mut client, ":s FAIL VERIFY INVALID_CODE alice :Wrong code");
        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "123456".into(),
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "VERIFY alice 000000\r\nVERIFY alice 123456\r\n"
        );
        hears(&mut client, ":s VERIFY SUCCESS alice :Welcome");
        assert_eq!(sent(&mut client), "JOIN #held\r\nJOIN #later\r\n");
    }

    #[test]
    fn a_late_registration_that_fails_lets_us_into_our_channels() {
        let mut client = negotiated(registering(), true, LATE);
        client.command(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        hears(&mut client, ":s 001 me :Welcome");
        sent(&mut client);
        hears(
            &mut client,
            ":s FAIL REGISTER ACCOUNT_EXISTS alice :Already taken",
        );
        assert_eq!(sent(&mut client), "JOIN #held\r\n");

        let mut config = registering();
        config.register = Some(account(Some("alice"), Some(":x")));
        let mut client = negotiated(config, true, LATE);
        client.command(
            Command::Join {
                channel: "#held".into(),
                key: None,
            },
            client.clock(),
        );
        sent(&mut client);
        hears(&mut client, ":s 001 me :Welcome");
        assert_eq!(sent(&mut client), "JOIN #held\r\n");
    }

    #[test]
    fn an_account_that_cannot_be_registered_stops_the_connection() {
        for (caps, secure, reason) in [
            ("batch", true, SaslFailure::NotOffered),
            (EARLY, false, SaslFailure::InsecureLink),
        ] {
            let mut client = negotiated(registering(), secure, caps);
            assert_eq!(sent(&mut client), "", "{reason:?}");
            assert!(events(&mut client).contains(&Event::SaslFailed { reason }));
        }
    }

    #[test]
    fn an_account_without_a_name_gets_our_nick() {
        let mut client = welcomed(Config::new("me"), LATE);
        client.command(
            Command::Register {
                registration: account(None, None),
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "REGISTER me * hunter2hunter2\r\n");
    }

    #[test]
    fn a_request_that_cannot_work_says_why_and_sends_nothing() {
        let invalid = |argument: &str| {
            Some(Refusal::Invalid {
                argument: argument.into(),
            })
        };
        let mut client = welcomed(Config::new("me"), LATE);
        client.command(
            Command::RequestRecovery {
                account: "alice".into(),
            },
            client.clock(),
        );
        assert_eq!(
            refusal(&mut client),
            Some(Refusal::NotOffered {
                capability: "draft/account-recovery".into()
            })
        );

        client.command(
            Command::Verify {
                account: "alice bob".into(),
                code: "1".into(),
            },
            client.clock(),
        );
        assert_eq!(refusal(&mut client), invalid("account"));
        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "1\r\nQUIT".into(),
            },
            client.clock(),
        );
        assert_eq!(refusal(&mut client), invalid("code"));
        client.command(
            Command::Register {
                registration: account(None, Some(":x")),
            },
            client.clock(),
        );
        assert_eq!(refusal(&mut client), invalid("email"));
        client.command(
            Command::Verify {
                account: "alice".into(),
                code: "1".repeat(500).as_str().into(),
            },
            client.clock(),
        );
        assert_eq!(refusal(&mut client), Some(Refusal::TooLong));
        assert_eq!(sent(&mut client), "");
    }

    #[test]
    fn a_recovered_account_gets_a_new_password() {
        let mut client = welcomed(Config::new("me"), "draft/account-recovery");
        client.command(
            Command::RequestRecovery {
                account: "alice".into(),
            },
            client.clock(),
        );
        hears(&mut client, ":s NOTE RECOVER CODE_SENT alice :Sent");
        client.command(
            Command::ConfirmRecovery {
                account: "alice".into(),
                code: "123456".into(),
            },
            client.clock(),
        );
        hears(
            &mut client,
            ":s NOTE RECOVER VERIFIED alice :Set a password",
        );
        client.command(
            Command::SetPassword {
                password: "new password".into(),
            },
            client.clock(),
        );
        hears(&mut client, ":s NOTE SETPASS SUCCESS :Changed");

        assert_eq!(
            sent(&mut client),
            "RECOVER REQUEST alice\r\nRECOVER CONFIRM alice 123456\r\nSETPASS :new password\r\n"
        );
        assert_eq!(
            accounts(&mut client),
            [
                AccountUpdate::RecoveryCodeSent {
                    account: "alice".into()
                },
                AccountUpdate::RecoveryVerified {
                    account: "alice".into()
                },
                AccountUpdate::PasswordChanged,
            ]
        );
    }

    #[test]
    fn an_authenticator_app_is_added_with_the_code_it_shows() {
        let mut client = welcomed(Config::new("me"), TWO_FACTOR);
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::EnrolTotp,
            },
            client.clock(),
        );
        let secret = sasl::encode(br#"{"secret":"JBSW","uri":"otpauth://totp/x"}"#);
        hears(
            &mut client,
            &alloc::format!(":s NOTE 2FA REGISTRATION_CHALLENGE totp {secret} :Scan it"),
        );
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::ConfirmTotp {
                    name: "phone".into(),
                    code: "123456".into(),
                },
            },
            client.clock(),
        );
        hears(&mut client, ":s 2FA ADD SUCCESS totp 7 :Added");

        assert_eq!(
            sent(&mut client),
            "2FA CHALLENGE totp\r\n2FA ADD totp phone 123456\r\n"
        );
        assert_eq!(
            factors(&mut client),
            [
                TwoFactorUpdate::Challenge {
                    kind: TwoFactorKind::Totp,
                    data: r#"{"secret":"JBSW","uri":"otpauth://totp/x"}"#.into()
                },
                TwoFactorUpdate::Added {
                    id: "7".into(),
                    kind: TwoFactorKind::Totp
                },
            ]
        );
    }

    #[test]
    fn a_provider_gets_its_token_in_pieces_after_the_server_is_ready() {
        let mut client = welcomed(Config::new("me"), TWO_FACTOR);
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::LinkProvider {
                    provider: "example".into(),
                    name: "work".into(),
                    token: "x".repeat(450).as_str().into(),
                },
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "2FA CHALLENGE oauth example\r\n");

        hears(
            &mut client,
            ":s NOTE 2FA REGISTRATION_CHALLENGE oauth example :Send it",
        );
        assert_eq!(
            sent(&mut client),
            alloc::format!(
                "2FA TOKEN {}\r\n2FA TOKEN {}\r\n2FA ADD oauth work\r\n",
                "x".repeat(400),
                "x".repeat(50)
            )
        );

        hears(
            &mut client,
            ":s NOTE 2FA REGISTRATION_CHALLENGE oauth example :Send it",
        );
        assert_eq!(sent(&mut client), "", "a token leaves once");
    }

    #[test]
    fn second_factors_are_listed_and_removed() {
        let mut client = welcomed(Config::new("me"), TWO_FACTOR);
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::List,
            },
            client.clock(),
        );
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::Enable,
            },
            client.clock(),
        );
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::Disable {
                    kind: TwoFactorKind::Totp,
                    proof: "123456".into(),
                },
            },
            client.clock(),
        );
        client.command(
            Command::ManageTwoFactor {
                request: TwoFactorRequest::Remove { id: "7".into() },
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "2FA LIST\r\n2FA ENABLE\r\n2FA DISABLE totp 123456\r\n2FA REMOVE 7\r\n"
        );

        for line in [
            ":s NOTE 2FA CREDENTIAL 7 totp phone 2026-01-02T03:04:05Z :Listed",
            ":s 2FA ENABLE SUCCESS :On",
            ":s 2FA DISABLE SUCCESS :Off",
            ":s 2FA REMOVE SUCCESS 7 :Gone",
            ":s NOTE 2FA NO_CREDENTIALS :None",
        ] {
            hears(&mut client, line);
        }
        assert_eq!(
            factors(&mut client),
            vec![
                TwoFactorUpdate::Credential {
                    id: "7".into(),
                    kind: TwoFactorKind::Totp,
                    name: "phone".into(),
                    added: "2026-01-02T03:04:05Z".into()
                },
                TwoFactorUpdate::Status { enabled: true },
                TwoFactorUpdate::Status { enabled: false },
                TwoFactorUpdate::Removed { id: "7".into() },
                TwoFactorUpdate::NoCredentials,
            ]
        );
    }

    #[test]
    fn a_kind_of_factor_we_do_not_know_still_reaches_the_host() {
        let mut client = welcomed(Config::new("me"), TWO_FACTOR);
        hears(
            &mut client,
            ":s NOTE 2FA CREDENTIAL 9 retina left 2026-01-02T03:04:05Z :Listed",
        );
        assert!(matches!(
            events(&mut client).as_slice(),
            [Event::ServerReply { code, .. }] if code == "CREDENTIAL"
        ));
    }

    #[test]
    fn a_new_account_never_prints_its_secrets() {
        let mut client = negotiated(registering(), true, EARLY);
        client.command(
            Command::SetPassword {
                password: "other secret".into(),
            },
            client.clock(),
        );
        let printed = alloc::format!("{client:?} {:?}", registering());
        assert!(!printed.contains("hunter2"));
        assert!(!printed.contains("other secret"));
    }
}
