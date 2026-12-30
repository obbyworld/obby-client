//! Turning what a host asks for into the lines that carry it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

use super::link::AfterLoss;
use super::pacing::{Lane, Paced};
use super::{Client, Event, Phase, SendFailure, checks};
use crate::command::{Command, SendOptions};
use crate::label::DEFAULT_TIMEOUT_MS;
use crate::monitor;

impl Client {
    /// Do something on this connection.
    ///
    /// Anything the server will echo back to us is left for that echo to record, so a message never
    /// lands twice. Without `echo-message` there is no echo coming, so we record it ourselves from
    /// the same line we sent, through the same path that would have handled the echo.
    pub fn command(&mut self, command: Command) {
        if matches!(command, Command::Quit { .. }) {
            self.link.after_loss = AfterLoss::StayDown;
        }
        if let Some(why) = self.objection(&command) {
            self.events.push_back(why);
            return;
        }
        // the ones that land in a conversation need the model, the rest are pure translation
        match command {
            Command::Send {
                id,
                target,
                text,
                kind,
                reply_to,
                context,
                tags,
            } => {
                let options = SendOptions {
                    kind,
                    reply_to,
                    context,
                    tags,
                };
                self.send_message_with_id(id, &target, &text, &options);
            }
            Command::SendMessage { target, text } => {
                for line in lines_of(&text) {
                    self.say(&Message::new("PRIVMSG", [target.as_str(), line]));
                }
            }
            Command::SendNotice { target, text } => {
                for line in lines_of(&text) {
                    self.say(&Message::new("NOTICE", [target.as_str(), line]));
                }
            }
            Command::SendAction { target, text } => {
                for line in lines_of(&text) {
                    let body = alloc::format!("\u{1}ACTION {line}\u{1}");
                    self.say(&Message::new("PRIVMSG", [target.clone(), body]));
                }
            }
            // both are remembered, because a reconnect has to reproduce them and the server will
            // not tell us what we asked for last time
            Command::Join { channel, key }
                if matches!(self.phase, Phase::Negotiating | Phase::Registering) =>
            {
                self.held_joins.push((channel, key));
            }
            Command::Join { channel, key } => self.send_join(channel, key),
            Command::AnswerLogin { answer } => self.take_login_answer(answer),
            Command::SubscribeMetadata { keys } => {
                for key in &keys {
                    if !self.metadata_subscriptions.contains(key) {
                        self.metadata_subscriptions.push(key.clone());
                    }
                }
                let mut params = alloc::vec!["*".to_string(), "SUB".to_string()];
                params.extend(keys);
                self.send_line_labeled(&Message::new("METADATA", params));
            }
            Command::MarkRead { target, at_ms } => self.set_marker(&target, at_ms),
            Command::WatchNicks { nicks } => self.set_watching(&nicks, true),
            Command::UnwatchNicks { nicks } => self.set_watching(&nicks, false),
            Command::FetchHistory {
                target,
                before_msgid,
                limit,
            } => {
                // a host asks for the history of the chat in front of the user, so we send its
                // catch-up before the paced ones
                self.send_catch_up_now(&target);
                let limit = self.history_limit(limit);
                let selector = if before_msgid.is_some() {
                    "BEFORE"
                } else {
                    "LATEST"
                };
                let line = Self::chathistory(selector, target, before_msgid.as_deref(), limit);
                self.send_line_labeled(&line);
            }
            #[cfg(feature = "voice")]
            Command::SendVoiceSignal { channel, signal } => self.say_in_call(&channel, signal),
            #[cfg(feature = "voice")]
            Command::RequestCallOffer { channel } => {
                self.want_call_offer(&self.isupport.fold(&channel));
            }
            other => {
                #[cfg(feature = "voice")]
                if matches!(other, Command::Quit { .. }) {
                    self.end_call(crate::call::CallEnd::Quit);
                }
                if let Some(line) = Self::wire(other) {
                    self.send_line_labeled(&line);
                }
            }
        }
    }

    fn send_join(&mut self, channel: String, key: Option<String>) {
        let folded = self.isupport.fold(&channel);
        // a host that rejoins its saved channels on connect asks for the ones the reconnect
        // already rejoined, and the server counts every JOIN against its flood limit
        let same_key = key
            .as_ref()
            .is_none_or(|key| self.channel_keys.get(&folded) == Some(key));
        // a server answers a JOIN for a channel we are already in with nothing at all
        if !self.is_member(&folded) {
            if same_key && self.pending_joins.is_pending(&folded) {
                return;
            }
            self.pending_joins.start(folded.clone(), self.monotonic_ms);
        }
        match &key {
            Some(key) => self.channel_keys.insert(folded, key.clone()),
            None => self.channel_keys.remove(&folded),
        };
        let line = match key {
            Some(key) => Message::new("JOIN", [channel, key]),
            None => Message::new("JOIN", [channel]),
        };
        self.send_line_labeled(&line);
    }

    /// What stops us from sending a command at all, as the event that says so.
    fn objection(&self, command: &Command) -> Option<Event> {
        if let Some(argument) = checks::bad_argument(command) {
            let argument = argument.to_string();
            return Some(match command {
                Command::Send { id, .. } => Event::SendFailed {
                    id: *id,
                    reason: SendFailure::Invalid { argument },
                },
                command => Event::CommandInvalid {
                    command: checks::name(command).to_string(),
                    argument,
                },
            });
        }
        let capability = checks::needed_capability(command)?;
        (!self.caps.has(capability)).then(|| Event::CommandRefused {
            command: checks::name(command).to_string(),
            capability: capability.to_string(),
        })
    }

    /// Turn a command into the line that carries it.
    ///
    /// `None` for a raw line that will not parse, which must not reach the wire half-formed.
    fn wire(command: Command) -> Option<Message> {
        Some(match command {
            Command::Send { .. }
            | Command::SendMessage { .. }
            | Command::SendNotice { .. }
            | Command::SendAction { .. }
            | Command::WatchNicks { .. }
            | Command::UnwatchNicks { .. } => return None,
            Command::Join { .. }
            | Command::AnswerLogin { .. }
            | Command::SubscribeMetadata { .. }
            | Command::MarkRead { .. }
            | Command::FetchHistory { .. } => return None,
            #[cfg(feature = "voice")]
            Command::SendVoiceSignal { .. } | Command::RequestCallOffer { .. } => return None,
            Command::Part { channel, reason } => match reason {
                Some(reason) => Message::new("PART", [channel, reason]),
                None => Message::new("PART", [channel]),
            },
            Command::SetNick { nick } => Message::new("NICK", [nick]),
            Command::SetTopic { channel, topic } => match topic {
                Some(topic) => Message::new(
                    "TOPIC",
                    [channel, lines_of(&topic).collect::<Vec<_>>().join(" ")],
                ),
                // an empty trailing parameter clears a topic; omitting it asks what the topic is
                None => Message::new("TOPIC", [channel, String::new()]),
            },
            Command::SetAway { message } => match message {
                Some(message) => Message::new("AWAY", [message]),
                None => Message::new("AWAY", [] as [String; 0]),
            },
            Command::SetTyping { target, state } => {
                let mut line = Message::new("TAGMSG", [target]);
                line.tags
                    .set(obby_proto::Tag::new("+typing", state.as_str()));
                line
            }
            Command::AddReaction {
                target,
                msgid,
                emoji,
            } => Self::reaction("+draft/react", &target, &msgid, &emoji),
            Command::RemoveReaction {
                target,
                msgid,
                emoji,
            } => Self::reaction("+draft/unreact", &target, &msgid, &emoji),
            Command::RedactMessage {
                target,
                msgid,
                reason,
            } => match reason {
                Some(reason) => Message::new("REDACT", [target, msgid, reason]),
                None => Message::new("REDACT", [target, msgid]),
            },
            Command::Whois { nick } => Message::new("WHOIS", [nick]),
            Command::RenameChannel {
                channel,
                new_name,
                reason,
            } => match reason {
                Some(reason) => Message::new("RENAME", [channel, new_name, reason]),
                None => Message::new("RENAME", [channel, new_name]),
            },
            Command::CreateInviteLink {
                channel,
                description,
            } => Self::invite_link(channel, description),
            Command::ListInviteLinks => Message::new("INVITELINK", ["LIST"]),
            Command::DeleteInviteLink { share_id } => {
                Message::new("INVITELINK", ["DELETE".to_string(), share_id])
            }
            Command::RedeemInviteCode { code } => Message::new("INVITECODE", [code]),
            Command::GenerateToken { service } => {
                Message::new("TOKEN", ["GENERATE".to_string(), service])
            }
            Command::SetMetadata { key, value } => match value {
                Some(value) => {
                    Message::new("METADATA", ["*".to_string(), "SET".to_string(), key, value])
                }
                // a SET with no value is how the specification spells a delete
                None => Message::new("METADATA", ["*".to_string(), "SET".to_string(), key]),
            },
            Command::Quit { reason } => match reason {
                Some(reason) => Message::new("QUIT", [reason]),
                None => Message::new("QUIT", [] as [String; 0]),
            },
            Command::SendRawLine { line } => Message::parse(&line).ok()?,
        })
    }

    /// Start or stop watching a set of nicks, in requests the server will accept whole.
    fn set_watching(&mut self, nicks: &[String], watching: bool) {
        let folded: Vec<obby_proto::CaseFolded> =
            nicks.iter().map(|nick| self.isupport.fold(nick)).collect();
        if watching {
            self.monitor.watch(folded);
        } else {
            self.monitor.unwatch(&folded);
        }
        let limit = self.isupport.number("MONITOR").unwrap_or(100) as usize;
        let verb = if watching { "+" } else { "-" };
        for chunk in monitor::batched(nicks, limit) {
            self.send_line(&Message::new("MONITOR", [verb.to_string(), chunk]));
        }
    }

    /// Ask for an invitation link to a channel, or to the network.
    ///
    /// The channel is positional, so a description with no channel in front of it needs the `*` the
    /// server itself uses to mean the whole network.
    fn invite_link(channel: Option<String>, description: Option<String>) -> Message {
        let mut params = alloc::vec!["CREATE".to_string()];
        match (channel, &description) {
            (Some(channel), _) => params.push(channel),
            (None, Some(_)) => params.push("*".to_string()),
            (None, None) => {}
        }
        params.extend(description);
        Message::new("INVITELINK", params)
    }

    fn reaction(tag: &str, target: &str, msgid: &str, emoji: &str) -> Message {
        let mut line = Message::new("TAGMSG", [target]);
        line.tags.set(obby_proto::Tag::new(tag, emoji));
        line.tags.set(obby_proto::Tag::new("+draft/reply", msgid));
        line
    }

    /// Send something that lands in a conversation, recording it ourselves if no echo is coming.
    fn say(&mut self, line: &Message) {
        if self.link.halted {
            return;
        }
        let mut line = line.clone();
        if alloc::format!("{line}").contains('\0') {
            self.write_line(&line);
            return;
        }
        if !self.caps.has("echo-message") {
            let mut echo = line.clone();
            echo.source = Some(self.our_source());
            self.fold(&echo, None);
        }
        if self.caps.has("labeled-response") {
            let label = self.labels.generate();
            line.tags.set(obby_proto::Tag::new("label", label.clone()));
            let goes_out_at = self
                .monotonic_ms
                .saturating_add(self.pacer.wait_ms(self.monotonic_ms));
            self.labels.register(
                label,
                goes_out_at.saturating_add(DEFAULT_TIMEOUT_MS),
                line.command.clone(),
            );
        }
        self.pacer.queue(
            Lane::Send,
            Paced {
                lines: alloc::vec![line],
                part: None,
            },
        );
        self.release_paced();
    }
}

/// The non-empty lines of text a person typed, split at any CR or LF.
fn lines_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\r', '\n']).filter(|line| !line.is_empty())
}
