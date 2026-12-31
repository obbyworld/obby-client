//! Whether a command may go out, and the requests whose answers we wait for.

use alloc::string::{String, ToString};
use obby_proto::{MAX_LINE_BYTES, RawMessage};

use super::abilities::{LABELS, needed_tags};
use super::account::two_factor_line;
use super::bouncer::bouncer_line;
use super::{Client, ConnectionPhase, Event, checks};
use crate::command::Command;

/// Why we did not send a command.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum Refusal {
    /// We are not connected, and it means nothing to the next connection.
    Disconnected,
    /// This server does not offer it.
    NotOffered {
        /// The capability it needs, or the client tag that the server drops, such as
        /// `+draft/unreact`.
        capability: String,
    },
    /// It carries a password, a token or a code, or asks for one, and the link is not encrypted.
    InsecureLink,
    /// An argument holds something no server takes.
    Invalid {
        /// Which argument.
        argument: String,
    },
    /// It does not fit in one line, and half a password or half an address is a wrong one.
    TooLong,
    /// No bot in this chat offers a command by this name.
    #[cfg(feature = "obby")]
    UnknownBotCommand,
    /// An option of a bot command is not what the bot asks for.
    #[cfg(feature = "obby")]
    BotOption {
        /// The name of the option.
        option: String,
        /// What is wrong with it.
        problem: crate::extensions::BotOptionProblem,
    },
    /// The stored encryption keys could not be read, so the user has to load others or make a new
    /// identity first.
    #[cfg(feature = "e2ee")]
    KeysUnavailable,
}

impl Client {
    /// What stops us from sending a command.
    pub(super) fn refusal(&self, command: &Command) -> Option<Refusal> {
        if let Some(argument) = checks::bad_argument(command) {
            return Some(Refusal::Invalid {
                argument: argument.to_string(),
            });
        }
        #[cfg(feature = "e2ee")]
        if let Command::Encryption { nick, .. } = command {
            if self.chats.has_no_keys() {
                return Some(Refusal::KeysUnavailable);
            }
            if self.person_in(nick).is_none() {
                return Some(Refusal::Invalid {
                    argument: "nick".to_string(),
                });
            }
        }
        let is_awaited = matches!(command, Command::LogInAsOperator { .. })
            || checks::wanted_id(command).is_some();
        let is_too_early = is_awaited && self.phase != ConnectionPhase::Registered;
        let is_down = self.phase == ConnectionPhase::Disconnected;
        if is_too_early || is_down && !self.outlives_link(command) {
            return Some(Refusal::Disconnected);
        }
        let needed = match command {
            Command::SetNamedMode { name, .. } if self.named_modes.letter(name).is_some() => &[],
            _ => checks::needed_capabilities(command),
        };
        let missing = needed
            .first()
            .filter(|_| !needed.iter().any(|name| self.caps.has(name)))
            .copied()
            .or_else(|| self.missing_for(needed_tags(command).iter().copied()))
            .or_else(|| {
                let is_wanted = checks::wanted_id(command).is_some();
                (is_wanted && !self.caps.has(LABELS)).then_some(LABELS)
            });
        if let Some(missing) = missing {
            return Some(Refusal::NotOffered {
                capability: missing.to_string(),
            });
        }
        (checks::is_secret(command) && !self.may_send_secrets()).then_some(Refusal::InsecureLink)
    }

    /// True for a command that needs no connection now: we remember it for the next one, act on it
    /// ourselves, or fail it with an event of its own.
    fn outlives_link(&self, command: &Command) -> bool {
        match command {
            Command::Send { .. }
            | Command::History { .. }
            | Command::MarkRead { .. }
            | Command::SetAway { .. }
            | Command::SubscribeMetadata { .. }
            | Command::WatchNicks { .. }
            | Command::UnwatchNicks { .. }
            | Command::ForgetConversation { .. }
            | Command::SetHighlights { .. }
            | Command::SetIgnored { .. }
            | Command::Quit { .. } => true,
            Command::Part { channel, .. } => {
                let channel = self.isupport.fold(channel);
                self.model.channel(&channel).is_some()
            }
            #[cfg(feature = "e2ee")]
            Command::Encryption { .. } | Command::ResetEncryptionIdentity => true,
            _ => false,
        }
    }

    pub(super) fn refuse(&mut self, command: &str, reason: Refusal) {
        self.events.push_back(Event::CommandRefused {
            command: command.to_string(),
            reason,
        });
    }

    /// Run a command whose answer we wait for. Any other comes back.
    pub(super) fn run_request(&mut self, command: Command) -> Option<Command> {
        let line = match &command {
            Command::Register { registration } => self.registration_line(registration),
            Command::Verify { account, code } => {
                RawMessage::new("VERIFY", [account.as_str(), code.expose()])
            }
            Command::RequestRecovery { account } => {
                RawMessage::new("RECOVER", ["REQUEST", account.as_str()])
            }
            Command::ConfirmRecovery { account, code } => {
                RawMessage::new("RECOVER", ["CONFIRM", account.as_str(), code.expose()])
            }
            Command::SetPassword { password } => RawMessage::new("SETPASS", [password.expose()]),
            Command::ManageTwoFactor { request } => two_factor_line(request),
            Command::SetPersistence { setting } => {
                RawMessage::new("PERSISTENCE", ["SET", setting.wire()])
            }
            Command::ManageBouncer { request } => bouncer_line(request),
            #[cfg(feature = "obby")]
            Command::GenerateToken { service } => {
                RawMessage::new("TOKEN", ["GENERATE", service.as_str()])
            }
            #[cfg(feature = "obby")]
            Command::RegisterPush {
                endpoint,
                p256dh,
                auth,
            } => {
                let keys = alloc::format!("p256dh={p256dh};auth={}", auth.expose());
                RawMessage::new("WEBPUSH", ["REGISTER", endpoint.as_str(), &keys])
            }
            #[cfg(feature = "obby")]
            Command::UnregisterPush { endpoint } => {
                RawMessage::new("WEBPUSH", ["UNREGISTER", endpoint.as_str()])
            }
            _ => return Some(command),
        };
        if self.fits(&line) {
            self.send_line(&line);
            self.remember_request(command);
        } else {
            self.refuse(checks::name(&command), Refusal::TooLong);
        }
        None
    }

    /// Keep what the answer to a request needs.
    fn remember_request(&mut self, command: Command) {
        match command {
            Command::Register { .. } | Command::Verify { .. } => self.await_registration(),
            Command::ManageTwoFactor { request } => self.remember_provider(request),
            #[cfg(feature = "obby")]
            Command::GenerateToken { service } => self.tokens_asked.push(service),
            _ => {}
        }
    }

    /// Handle an answer to one of these commands. False when the line is about something else.
    pub(super) fn handle_request_reply(&mut self, message: &RawMessage) -> bool {
        #[cfg(feature = "obby")]
        if self.handle_token(message) || self.handle_push(message) {
            return true;
        }
        self.handle_account_reply(message)
            || self.handle_persistence(message)
            || self.handle_bouncer(message)
    }

    /// Handle the server refusing a command, after the host heard what it said.
    pub(super) fn request_failed(&mut self, command: &str, context: &[String]) {
        #[cfg(feature = "obby")]
        self.token_refused(command, context);
        #[cfg(not(feature = "obby"))]
        let _ = context;
        self.stop_when_unbound(command);
    }

    pub(super) fn fits(&self, line: &RawMessage) -> bool {
        let limit = self.isupport.number("LINELEN").map_or(MAX_LINE_BYTES, |n| {
            usize::try_from(n).unwrap_or(MAX_LINE_BYTES)
        });
        line.to_string().len() + "\r\n".len() <= limit.max(MAX_LINE_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::super::testing::{events, negotiated, sent};
    use super::super::{BouncerRequest, Config, Registration, TwoFactorKind, TwoFactorRequest};
    use super::*;

    const OFFERED: &str = "draft/account-registration draft/account-recovery draft/account-2fa \
         draft/authtoken draft/webpush soju.im/bouncer-networks";

    fn secret_commands() -> Vec<Command> {
        let mut commands = vec![
            Command::Register {
                registration: Registration {
                    account: None,
                    email: None,
                    password: "hunter2".into(),
                },
            },
            Command::Verify {
                account: "alice".into(),
                code: "123456".into(),
            },
            Command::ConfirmRecovery {
                account: "alice".into(),
                code: "123456".into(),
            },
            Command::SetPassword {
                password: "hunter2".into(),
            },
            Command::ManageBouncer {
                request: BouncerRequest::Add {
                    attributes: [("pass".to_string(), "hunter2".into())].into(),
                },
            },
            #[cfg(feature = "obby")]
            Command::GenerateToken {
                service: "filehost".into(),
            },
            #[cfg(feature = "obby")]
            Command::RegisterPush {
                endpoint: "https://push.example/a".into(),
                p256dh: "key".into(),
                auth: "secret".into(),
            },
        ];
        commands.extend(
            [
                TwoFactorRequest::EnrolTotp,
                TwoFactorRequest::EnrolPasskey,
                TwoFactorRequest::ConfirmTotp {
                    name: "phone".into(),
                    code: "123456".into(),
                },
                TwoFactorRequest::Disable {
                    kind: TwoFactorKind::Totp,
                    proof: "123456".into(),
                },
            ]
            .map(|request| Command::ManageTwoFactor { request }),
        );
        commands
    }

    #[test]
    fn a_secret_never_leaves_over_a_link_anyone_can_read() {
        let mut client = negotiated(Config::new("me"), false, OFFERED);
        sent(&mut client);
        events(&mut client);
        for command in secret_commands() {
            client.send(command.clone(), client.clock());
            assert_eq!(sent(&mut client), "", "{command:?}");
            assert_eq!(
                events(&mut client),
                [Event::CommandRefused {
                    command: checks::name(&command).into(),
                    reason: Refusal::InsecureLink
                }]
            );
        }
    }

    #[test]
    fn a_secret_leaves_over_an_open_link_the_person_said_they_trust() {
        let mut config = Config::new("me");
        config.allow_insecure_login = true;
        let mut client = negotiated(config, false, OFFERED);
        sent(&mut client);
        for command in secret_commands() {
            client.send(command.clone(), client.clock());
            assert_ne!(sent(&mut client), "", "{command:?}");
        }
    }
}
