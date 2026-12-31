//! Turning what a host asks for into the lines that carry it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, RawMessage};

use super::abilities::TYPING;
use super::caught_up::CatchingUp;
use super::link::AfterLoss;
use super::pacing::Lane;
#[cfg(feature = "obby")]
use super::sending::BOT_CHANGE;
use super::{Client, ConnectionPhase, Event, SendFailure, checks};
use crate::command::Command;
#[cfg(feature = "obby")]
use crate::extensions::BotChange;
use crate::model::{MessageKey, MessageLog};
use crate::monitor;
use crate::secret::Secret;
use crate::session::{ModelChange, Parted, read_marker_moved};
use crate::timer::Now;

impl Client {
    /// Do something on this connection.
    ///
    /// Anything the server will echo back to us is left for that echo to record, so a message never
    /// lands twice. Without `echo-message` there is no echo coming, so we record it ourselves from
    /// the same line we sent, through the same path that would have handled the echo.
    ///
    /// ```
    /// # use obby_client::{Client, Command, Config, Now, SendOptions};
    /// let mut client = Client::new(Config::new("mynick"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.handle_bytes(b":irc.example.org 001 mynick :Welcome\r\n", now);
    /// while client.poll_transmit().is_some() {}
    ///
    /// let join = Command::Join {
    ///     channel: "#obby".into(),
    ///     key: None,
    /// };
    /// client.send(join, now);
    /// let say = Command::Send {
    ///     id: 1,
    ///     target: "#obby".into(),
    ///     text: "hello there".into(),
    ///     options: SendOptions::default(),
    /// };
    /// client.send(say, now);
    ///
    /// assert_eq!(client.poll_transmit(), Some(b"JOIN #obby\r\n".to_vec()));
    /// assert_eq!(
    ///     client.poll_transmit(),
    ///     Some(b"PRIVMSG #obby :hello there\r\n".to_vec()),
    /// );
    /// ```
    pub fn send(&mut self, command: Command, now: Now) {
        self.set_clocks(now);
        if matches!(command, Command::Quit { .. }) {
            #[cfg(feature = "voice")]
            self.end_call(crate::call::CallEnd::Quit);
            self.link.after_loss = AfterLoss::StayDown;
        }
        if let Some(why) = self.objection(&command) {
            self.events.push_back(why);
            return;
        }
        self.enter_before(&command);
        // the ones that land in a conversation need the model, the rest are pure translation
        match command {
            Command::Send {
                id,
                target,
                text,
                options,
            } => self.send_message_with_id(id, &target, text.expose(), &options),
            #[cfg(feature = "e2ee")]
            Command::Encryption { nick, action } => self.act_on_encryption(&nick, action),
            #[cfg(feature = "e2ee")]
            Command::ResetEncryptionIdentity => self.reset_identity(),
            // both are remembered, because a reconnect has to reproduce them and the server will
            // not tell us what we asked for last time
            Command::Join { channel, key }
                if matches!(
                    self.phase,
                    ConnectionPhase::Negotiating | ConnectionPhase::Registering
                ) || self.is_registering() =>
            {
                self.held_joins.push((channel, key));
            }
            Command::Join { channel, key } => self.send_join(&channel, key.as_ref()),
            Command::AnswerLogin { answer } => self.take_login_answer(answer),
            Command::SubscribeMetadata { keys } => self.subscribe_metadata(keys),
            edit @ (Command::AddReaction { .. }
            | Command::RemoveReaction { .. }
            | Command::RedactMessage { .. }) => self.send_edit(edit),
            #[cfg(feature = "obby")]
            Command::RunBotCommand {
                target,
                bot,
                name,
                options,
                private,
            } => self.run_bot_command(&target, bot.as_deref(), &name, &options, private),
            Command::MarkRead { target, at_ms } => self.set_marker(&target, at_ms),
            Command::WatchNicks { nicks } => self.set_watching(&nicks, true),
            Command::UnwatchNicks { nicks } => self.set_watching(&nicks, false),
            Command::ForgetConversation { nick, newest } => {
                self.forget_conversation(&nick, newest);
            }
            Command::ReadPushed { line } => self.read_pushed(line.expose()),
            Command::SetHighlights { words } => self.model.attention.highlights = words,
            Command::SetIgnored { masks } => self.ignore(masks),
            Command::History {
                id,
                target,
                range,
                limit,
            } => self.fetch_page(id, target, &range, limit),
            #[cfg(feature = "voice")]
            Command::SendVoiceSignal { channel, signal } => self.say_in_call(&channel, signal),
            #[cfg(feature = "voice")]
            Command::RequestCallOffer { channel } => {
                self.want_call_offer(&self.isupport.fold(&channel));
            }
            Command::Part { ref channel, .. } if self.leave_unjoined(channel) => {}
            Command::SetTyping { .. } if !self.takes_typing() => {}
            // the answer to a labelled line comes in one batch, and a batch holds fewer lines than
            // a large network has channels
            Command::ListChannels { filters } => {
                let filters = (!filters.is_empty()).then(|| filters.join(","));
                let line = RawMessage::new("LIST", filters);
                self.await_channel_list(self.goes_out_ms(&line));
                self.send_line(&line);
            }
            Command::SetNamedMode {
                id,
                channel,
                name,
                set,
                value,
            } => {
                let line = self.named_mode_line(channel, &name, set, value);
                self.send_wanted(id, line);
            }
            Command::LogInAsOperator { id, name, password } => {
                let line = RawMessage::new("OPER", [name.as_str(), password.expose()]);
                self.send_wanted(Some(id), line);
            }
            Command::FetchMetadata { targets } => {
                for target in targets {
                    let line = RawMessage::new("METADATA", [target, "LIST".to_string()]);
                    self.pacer.queue_once(Lane::Profile, line);
                }
                self.release_paced();
            }
            other => self.send_one_line(other),
        }
    }

    fn send_one_line(&mut self, command: Command) {
        match &command {
            Command::RequestModes { channel } if self.caps.has("draft/named-modes") => {
                self.send_line(&RawMessage::new("PROP", [channel.clone()]));
            }
            Command::SetNick { .. } => self.keep_this_nick(),
            Command::Whois { nick } => {
                let key = self.isupport.fold(nick);
                self.model.whois_or_insert(key, nick);
            }
            Command::SetAway { message } => self.away.clone_from(message),
            _ => {}
        }
        let id = checks::wanted_id(&command);
        if let Some(line) = self.run_request(command).and_then(Self::wire) {
            self.send_wanted(id, line);
        }
    }

    /// Somebody stopped typing before a server with no room for the line would read it.
    fn takes_typing(&self) -> bool {
        self.missing_for(TYPING.iter().copied()).is_none() && self.takes_command()
    }

    /// Join our channels now when we still wait to, so that what the host does there comes behind it.
    fn enter_before(&mut self, command: &Command) {
        let needs_no_channel = matches!(
            command,
            Command::FetchMetadata { .. }
                | Command::SubscribeMetadata { .. }
                | Command::ReadPushed { .. }
                | Command::SetHighlights { .. }
                | Command::SetIgnored { .. }
                | Command::Quit { .. }
        );
        if self.catching_up == CatchingUp::Entering && !needs_no_channel {
            self.join_channels();
        }
    }

    fn subscribe_metadata(&mut self, keys: Vec<String>) {
        for key in &keys {
            if !self.metadata_subscriptions.contains(key) {
                self.metadata_subscriptions.push(key.clone());
            }
        }
        let mut params = alloc::vec!["*".to_string(), "SUB".to_string()];
        params.extend(keys);
        self.send_line(&RawMessage::new("METADATA", params));
    }

    fn send_join(&mut self, channel: &str, key: Option<&Secret>) {
        let folded = self.isupport.fold(channel);
        // a host that rejoins its saved channels on connect asks for the ones the reconnect
        // already rejoined, and the server counts every JOIN against its flood limit
        let same_key = key.is_none() || self.channel_keys.get(&folded) == key;
        let is_leaving = self.pending_joins.is_leaving(&folded);
        let is_pending = self.pending_joins.is_pending(&folded);
        if same_key && is_pending && !is_leaving {
            return;
        }
        let line = join_line(channel, key);
        // a server answers a JOIN for a channel we are already in with nothing at all
        if is_pending || is_leaving || !self.is_member(&folded) {
            (self.pending_joins).start(folded.clone(), self.goes_out_ms(&line));
        }
        match key {
            Some(key) => self.channel_keys.insert(folded, key.clone()),
            None => self.channel_keys.remove(&folded),
        };
        self.send_line(&line);
    }

    /// When a line goes out if we send it now. One that has to wait has no deadline before it does.
    pub(super) fn goes_out_ms(&self, line: &RawMessage) -> u64 {
        self.lane_of(line).map_or(self.monotonic_ms, |_| u64::MAX)
    }

    /// Note the channels of a `PART` we send next.
    pub(super) fn note_leaving(&mut self, part: &RawMessage) {
        let goes_out_ms = self.goes_out_ms(part);
        for channel in part.param(0).unwrap_or_default().split(',') {
            let channel = self.isupport.fold(channel);
            self.pending_joins.leave(channel, goes_out_ms);
        }
    }

    /// Forget a channel we hold and are not in. False when only the server can take us out of it.
    fn leave_unjoined(&mut self, channel: &str) -> bool {
        let key = self.isupport.fold(channel);
        if self.is_member(&key) || self.pending_joins.is_pending(&key) {
            return false;
        }
        self.pending_joins.finish(&key);
        self.forget_channel(&key)
    }

    /// Drop a channel we hold, with its messages and its key. False when we hold no such channel.
    pub(super) fn forget_channel(&mut self, channel: &CaseFolded) -> bool {
        self.channel_keys.remove(channel);
        let left = self.model.remove_channel(channel);
        let is_held = left.is_some();
        self.events.extend(left.map(|left| Event::ModelChanged {
            change: ModelChange::ChannelParted {
                channel: left.name,
                why: Parted::Left,
            },
        }));
        is_held
    }

    /// Drop a private conversation, and leave what we said there and have no answer for out of it.
    fn forget_conversation(&mut self, nick: &str, newest: Option<MessageKey>) {
        let key = self.isupport.fold(nick);
        let held = self.model.log(&key).and_then(MessageLog::last);
        if held.is_some_and(|held| Some(held.key) > newest) {
            return;
        }
        if self.sending.forget(&key) {
            // the server can have a message that the connection ends before we hear about
            (self.model).forget_until(key.clone(), nick, self.wall_clock.latest_ms());
        }
        if let Some(query) = self.model.forget_conversation(&key) {
            let change = ModelChange::ConversationForgotten { nick: query.nick };
            self.events.push_back(Event::ModelChanged { change });
            #[cfg(feature = "obby")]
            self.show_bot(key.as_str(), false);
        }
    }

    /// What stops us from sending a command at all, as the event that says so.
    fn objection(&self, command: &Command) -> Option<Event> {
        let refusal = self.refusal(command)?;
        let refused = |reason| Event::CommandRefused {
            command: checks::name(command).to_string(),
            reason,
        };
        let id = match command {
            Command::Send { id, .. }
            | Command::History { id, .. }
            | Command::LogInAsOperator { id, .. } => Some(*id),
            _ => checks::wanted_id(command),
        };
        let Some(id) = id else {
            return Some(refused(refusal));
        };
        Some(match (command, SendFailure::try_from(refusal)) {
            (Command::History { target, .. }, Ok(reason)) => Event::HistoryFailed {
                id,
                target: target.clone(),
                reason,
            },
            (_, Ok(reason)) => Event::SendFailed { id, reason },
            (_, Err(refusal)) => refused(refusal),
        })
    }

    /// Turn a command into the line that carries it.
    ///
    /// `None` for a raw line that will not parse, which must not reach the wire half-formed, and for
    /// a command that is more than one line.
    pub(super) fn wire(command: Command) -> Option<RawMessage> {
        Some(match command {
            Command::Part { channel, reason } => match reason {
                Some(reason) => RawMessage::new("PART", [channel, reason]),
                None => RawMessage::new("PART", [channel]),
            },
            Command::SetNick { nick } => RawMessage::new("NICK", [nick]),
            Command::SetTopic { channel, topic, .. } => match topic {
                Some(topic) => {
                    let lines = topic.split(['\r', '\n']).filter(|line| !line.is_empty());
                    RawMessage::new("TOPIC", [channel, lines.collect::<Vec<_>>().join(" ")])
                }
                // an empty trailing parameter clears a topic; omitting it asks what the topic is
                None => RawMessage::new("TOPIC", [channel, String::new()]),
            },
            Command::SetAway { message } => match message {
                Some(message) => RawMessage::new("AWAY", [message]),
                None => RawMessage::new("AWAY", [] as [String; 0]),
            },
            Command::SetTyping { target, state } => {
                let mut line = RawMessage::new("TAGMSG", [target]);
                line.tags
                    .set(obby_proto::MessageTag::new("+typing", state.as_str()));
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
                Some(reason) => RawMessage::new("REDACT", [target, msgid, reason]),
                None => RawMessage::new("REDACT", [target, msgid]),
            },
            Command::Whois { nick } => RawMessage::new("WHOIS", [nick]),
            Command::RenameChannel {
                channel,
                new_name,
                reason,
            } => match reason {
                Some(reason) => RawMessage::new("RENAME", [channel, new_name, reason]),
                None => RawMessage::new("RENAME", [channel, new_name]),
            },
            Command::CreateInviteLink {
                channel,
                description,
            } => Self::invite_link(channel, description),
            Command::ListInviteLinks => RawMessage::new("INVITELINK", ["LIST"]),
            Command::DeleteInviteLink { share_id } => {
                RawMessage::new("INVITELINK", ["DELETE".to_string(), share_id])
            }
            Command::RedeemInviteCode { code } => RawMessage::new("INVITECODE", [code]),
            // a SET with no value is how the specification spells a delete
            Command::SetMetadata { target, key, value } => {
                let target = target.unwrap_or_else(|| "*".to_string());
                let params = [target, "SET".to_string(), key];
                RawMessage::new("METADATA", params.into_iter().chain(value))
            }
            Command::Kick {
                channel,
                nick,
                reason,
                ..
            } => RawMessage::new("KICK", [channel, nick].into_iter().chain(reason)),
            Command::SetMode {
                target,
                modes,
                args,
                ..
            } => RawMessage::new("MODE", [target, modes].into_iter().chain(args)),
            Command::RequestModes { channel } => RawMessage::new("MODE", [channel]),
            Command::ListMasks { channel, mode } => {
                RawMessage::new("MODE", [channel, mode.to_string()])
            }
            Command::Invite { nick, channel, .. } => RawMessage::new("INVITE", [nick, channel]),
            #[cfg(feature = "obby")]
            Command::ManageBot { nick, change, .. } => {
                let verb = match change {
                    BotChange::Approve => "APPROVE",
                    BotChange::Suspend => "SUSPEND",
                    BotChange::Unsuspend => "UNSUSPEND",
                    BotChange::Delete => "DELETE",
                };
                RawMessage::new(BOT_CHANGE, [verb, nick.as_str()])
            }
            Command::SetRealname { realname } => RawMessage::new("SETNAME", [realname]),
            Command::Quit { reason } => match reason {
                Some(reason) => RawMessage::new("QUIT", [reason]),
                None => RawMessage::new("QUIT", [] as [String; 0]),
            },
            Command::SendRawLine { line } => RawMessage::parse(line.expose())
                .unwrap_or_else(|_| RawMessage::new("", [] as [&str; 0])),
            _ => return None,
        })
    }

    fn ignore(&mut self, masks: Vec<String>) {
        self.model.attention.ignored = masks;
        self.mark_ignored();
        for (chat, who) in self.model.ignored_typing(self.isupport.casemapping()) {
            self.expire_typing(chat.as_str(), who.as_str());
        }
    }

    /// Mark the messages we hold by the masks we have now, and tell the host which counts that
    /// changed.
    pub(super) fn mark_ignored(&mut self) {
        let changed = self.model.mark_ignored(self.isupport.casemapping());
        let moved = changed.into_iter().map(|(name, chat)| Event::ModelChanged {
            change: read_marker_moved(name, &chat),
        });
        self.events.extend(moved);
    }

    /// Start or stop watching a set of nicks, in requests the server will accept whole.
    fn set_watching(&mut self, nicks: &[String], watching: bool) {
        let casemapping = self.isupport.casemapping();
        if watching {
            self.monitor.watch(casemapping, nicks);
        } else {
            self.monitor.unwatch(casemapping, nicks);
        }
        let limit = self.isupport.number("MONITOR").unwrap_or(100) as usize;
        let verb = if watching { "+" } else { "-" };
        for chunk in monitor::batched(nicks, limit) {
            self.send_line(&RawMessage::new("MONITOR", [verb.to_string(), chunk]));
        }
    }

    /// Ask for an invitation link to a channel, or to the network.
    ///
    /// The channel is positional, so a description with no channel in front of it needs the `*` the
    /// server itself uses to mean the whole network.
    fn invite_link(channel: Option<String>, description: Option<String>) -> RawMessage {
        let mut params = alloc::vec!["CREATE".to_string()];
        match (channel, &description) {
            (Some(channel), _) => params.push(channel),
            (None, Some(_)) => params.push("*".to_string()),
            (None, None) => {}
        }
        params.extend(description);
        RawMessage::new("INVITELINK", params)
    }

    fn reaction(tag: &str, target: &str, msgid: &str, emoji: &str) -> RawMessage {
        let mut line = RawMessage::new("TAGMSG", [target]);
        line.tags.set(obby_proto::MessageTag::new(tag, emoji));
        line.tags
            .set(obby_proto::MessageTag::new("+draft/reply", msgid));
        line
    }
}

pub(super) fn join_line(channel: &str, key: Option<&Secret>) -> RawMessage {
    let params = [channel].into_iter().chain(key.map(Secret::expose));
    RawMessage::new("JOIN", params)
}
