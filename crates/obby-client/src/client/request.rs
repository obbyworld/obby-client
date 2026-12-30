//! Requests that depend on what the server offers and on whether the link is encrypted.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{MAX_LINE_BYTES, Message};

use super::{Client, Event};
use crate::command::Command;

/// Why we sent no request at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Refusal {
    /// This server does not offer it, or there is no server yet.
    NotOffered,
    /// It carries a password or a token, and the link is not encrypted.
    InsecureLink,
    /// A value is empty, too long for one line, or holds what the protocol has no room for.
    Invalid,
}

/// One request, before we know whether it may go out.
pub(super) struct Request<'a> {
    pub(super) capabilities: &'a [&'a str],
    pub(super) command: &'a str,
    pub(super) params: Vec<String>,
    pub(super) secret: bool,
}

impl<'a> Request<'a> {
    pub(super) fn new<const N: usize>(
        capabilities: &'a [&'a str],
        command: &'a str,
        params: [&str; N],
    ) -> Self {
        Self {
            capabilities,
            command,
            params: params.into_iter().map(ToString::to_string).collect(),
            secret: false,
        }
    }

    pub(super) fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    /// True when every value stays the one parameter it is meant to be.
    fn is_sound(&self) -> bool {
        let Some((last, middle)) = self.params.split_last() else {
            return true;
        };
        let breaks = |param: &String| param.is_empty() || param.contains(['\r', '\n', '\0']);
        !breaks(last)
            && !middle
                .iter()
                .any(|param| breaks(param) || param.contains(' ') || param.starts_with(':'))
    }
}

impl Client {
    /// Run a command that asks the server for something it may not offer. Any other comes back.
    pub(super) fn run_request(&mut self, command: Command) -> Option<Command> {
        match command {
            Command::Register {
                account,
                email,
                password,
            } => self.send_register(account, email, password),
            Command::Verify { account, code } => self.send_verify(&account, &code),
            Command::RequestRecovery { account } => self.send_recovery_request(&account),
            Command::ConfirmRecovery { account, code } => self.send_recovery_code(&account, &code),
            Command::SetPassword { password } => self.send_new_password(password),
            Command::ManageTwoFactor { request } => self.send_two_factor(request),
            Command::SetPersistence { setting } => self.send_persistence(setting),
            Command::ManageBouncer { request } => self.send_bouncer_request(request),
            #[cfg(feature = "obby")]
            Command::GenerateToken { service } => self.ask_for_token(service),
            #[cfg(feature = "obby")]
            Command::RegisterPush {
                endpoint,
                p256dh,
                auth,
            } => self.send_push_registration(&endpoint, &p256dh, &auth),
            #[cfg(feature = "obby")]
            Command::UnregisterPush { endpoint } => self.send_push_removal(&endpoint),
            other => {
                if matches!(other, Command::SetNick { .. }) {
                    self.keep_this_nick();
                }
                return Some(other);
            }
        }
        None
    }

    /// Handle an answer to one of these commands. False when the line is about something else.
    pub(super) fn handle_request_reply(&mut self, message: &Message) -> bool {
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

    /// Send a request, or tell the host why it stays here. True when it went out.
    pub(super) fn request(&mut self, request: Request<'_>) -> bool {
        let offered = request.capabilities.iter().any(|name| self.caps.has(name));
        let is_sound = request.is_sound();
        let line = Message::new(request.command, request.params);
        let refusal = if !offered {
            Refusal::NotOffered
        } else if request.secret && !self.may_send_secrets() {
            Refusal::InsecureLink
        } else if !is_sound || !self.fits(&line) {
            Refusal::Invalid
        } else {
            return self.send_labeled(&line).is_ok();
        };
        self.refuse_request(request.command, refusal);
        false
    }

    /// The server cuts a longer line, and half a password or half an address is a wrong one.
    fn fits(&self, line: &Message) -> bool {
        let limit = self.isupport.number("LINELEN").map_or(MAX_LINE_BYTES, |n| {
            usize::try_from(n).unwrap_or(MAX_LINE_BYTES)
        });
        line.to_string().len() + "\r\n".len() <= limit.max(MAX_LINE_BYTES)
    }

    pub(super) fn refuse_request(&mut self, command: &str, reason: Refusal) {
        self.events.push_back(Event::RequestRefused {
            command: command.to_string(),
            reason,
        });
    }
}
