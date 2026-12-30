//! Requests that depend on what the server offers and on whether the link is encrypted.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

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
    /// A value is empty, or holds a space or a line break where the protocol has no room for one.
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
        self.handle_account_reply(message)
            || self.handle_persistence(message)
            || self.handle_bouncer(message)
    }

    /// Send a request, or tell the host why it stays here. True when it went out.
    pub(super) fn request(&mut self, request: Request<'_>) -> bool {
        let offered = request.capabilities.iter().any(|name| self.caps.has(name));
        let refusal = if !offered {
            Refusal::NotOffered
        } else if request.secret && !self.may_send_secrets() {
            Refusal::InsecureLink
        } else if !request.is_sound() {
            Refusal::Invalid
        } else {
            return self
                .send_labeled(&Message::new(request.command, request.params))
                .is_ok();
        };
        self.refuse_request(request.command, refusal);
        false
    }

    pub(super) fn refuse_request(&mut self, command: &str, reason: Refusal) {
        self.events.push_back(Event::RequestRefused {
            command: command.to_string(),
            reason,
        });
    }
}
