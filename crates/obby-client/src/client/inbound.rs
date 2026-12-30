//! What a registered connection hears: batches, tag-only messages, presence and standard replies.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Message, Tags};

use super::pacing::Lane;
use super::sending::refusal;
use super::{Client, Event, Phase, Severity};
use crate::batch::{ClosedBatch, is_history};
use crate::monitor;
use crate::sasl::SaslFailure;
use crate::session::{self, Change, Parted};
use crate::timer::{ANSWER_TIMEOUT_MS, Deadline, TYPING_EXPIRY_MS};

/// The tags of a `TAGMSG` that only mean something while they are fresh.
const LIVE_ONLY_TAGS: &[&str] = &[
    "+typing",
    #[cfg(feature = "voice")]
    crate::voice::RTC_TAG,
    #[cfg(feature = "obby")]
    crate::extensions::BOT_INFO_TAG,
    #[cfg(feature = "obby")]
    crate::extensions::BOT_COMMANDS_TAG,
];

/// The most text one joined multiline message holds. A server states its own limit, and this one
/// holds when it does not or when it sends more.
const MAX_JOINED_BYTES: usize = 64 * 1024;

/// The batch type that wraps one message a server split across several lines.
const MULTILINE_BATCH: &str = "draft/multiline";

/// The batch type that lists the chats with something new.
const TARGETS_BATCH: &str = "draft/chathistory-targets";

/// The tag on a line that continues the previous one with no line break between them.
const MULTILINE_CONCAT: &str = "draft/multiline-concat";

impl Client {
    pub(super) fn handle_batch(&mut self, message: &Message) {
        let reference = message.param(0).unwrap_or_default();
        if reference.starts_with('+') {
            self.batches.open(message);
            return;
        }
        if let Some(closed) = self.batches.close(message) {
            let label = closed.tags.get("label").map(ToString::to_string);
            self.drain_batch(closed);
            // an inner batch closing says nothing about the reply it is part of
            if let Some(label) = label.filter(|_| !message.tags.contains("batch")) {
                self.settle_empty_history(&label);
                self.settle_label(&label);
            }
        }
    }

    fn drain_batch(&mut self, mut closed: ClosedBatch) {
        self.dropped_lines = self.dropped_lines.saturating_add(closed.dropped);
        if closed.kind.eq_ignore_ascii_case(MULTILINE_BATCH) {
            let (joined, dropped) = join_multiline(closed.messages, &closed.tags);
            self.dropped_lines = self.dropped_lines.saturating_add(dropped);
            closed.messages = joined;
        }
        // a batch nested in history closes while the history is still arriving, so its lines wait
        // there with the rest
        if let Some(parent) = closed
            .parent
            .take_if(|parent| self.batches.history_of(parent).is_some())
        {
            for mut message in closed.messages {
                message
                    .tags
                    .set(obby_proto::Tag::new("batch", parent.clone()));
                self.batches.route(message);
            }
            return;
        }
        if is_history(&closed.kind)
            && let Some(target) = closed.params.first()
        {
            self.finish_page(target, &closed);
            return;
        }
        if closed.kind.eq_ignore_ascii_case(TARGETS_BATCH) {
            self.catch_up_people(&closed);
            return;
        }
        if session::whois::batch(&mut self.context(None), &closed.kind, &closed.messages) {
            return;
        }
        for message in &closed.messages {
            self.dispatch(message);
        }
    }

    /// Everything the session layer reads and writes, for live traffic or for one chat's history.
    pub(super) fn context<'a>(
        &'a mut self,
        history: Option<&'a mut session::Page>,
    ) -> session::Context<'a> {
        session::Context {
            model: &mut self.model,
            isupport: &self.isupport,
            latest_ms: &mut self.latest_ms,
            history,
            #[cfg(feature = "e2ee")]
            encryption: self.reading.take(),
        }
    }

    /// Whether the line about to be folded holds text that travelled encrypted, which we never
    /// repeat outside the message itself.
    pub(super) fn is_reading_private(&self) -> bool {
        #[cfg(feature = "e2ee")]
        return self
            .reading
            .as_ref()
            .is_some_and(crate::model::MessageEncryption::hides_text);
        #[cfg(not(feature = "e2ee"))]
        false
    }

    /// Tell the host about a line the model has no place for.
    pub(super) fn surface_unmodelled(
        &mut self,
        message: &Message,
        history: Option<&mut session::Page>,
    ) {
        let is_historical = history.is_some();
        if message.is("TAGMSG") {
            // these say what somebody is doing right now, so a replayed one is over
            if is_historical && LIVE_ONLY_TAGS.iter().any(|tag| message.tags.contains(tag)) {
                return;
            }
            if let Some(chat) = session::chat_of(&self.context(history), message) {
                self.events.push_back(Event::TagMessage {
                    target: chat.name,
                    sender: message
                        .source
                        .as_ref()
                        .map(|source| source.name.clone())
                        .unwrap_or_default(),
                    tags: session::kept_tags(message, &["batch", "label"]),
                    historical: is_historical,
                });
                return;
            }
        }
        self.events.push_back(Event::RawLine {
            message: message.clone(),
        });
    }

    /// Move what we keep about a channel by its name to its new one.
    fn follow_rename(&mut self, from: &str, to: &str) {
        self.rename_history(from, to);
        self.rename_marker(from, to);
        // a reconnect needs the key to get back in
        let (from, to) = (self.isupport.fold(from), self.isupport.fold(to));
        if let Some(key) = self.channel_keys.remove(&from) {
            self.channel_keys.insert(to, key);
        }
    }

    /// Fold one live line into the model and surface whatever it changed. `sent` is the host's id
    /// for the message the line is an echo of.
    pub(super) fn fold(&mut self, message: &Message, sent: Option<u64>) {
        #[cfg(feature = "voice")]
        self.watch_call(message);
        let is_private = self.is_reading_private();
        let Some(mut changes) = session::apply(&mut self.context(None), message) else {
            if !is_private {
                self.surface_unmodelled(message, None);
            }
            return;
        };
        for change in &mut changes {
            if let Change::MessageAdded {
                target, send_id, ..
            } = change
            {
                *send_id = sent;
                if !self.isupport.is_channel(target) {
                    self.ask_marker(target);
                }
            }
            // NAMES gives us nicks and prefixes and nothing else, so joining is when we go and ask
            // who these people actually are
            if let Change::ChannelJoined { channel } = change {
                self.pending_joins.finish(&self.isupport.fold(channel));
                self.request_who(channel);
            }
            if let Change::ChannelRenamed { from, to } = change {
                self.follow_rename(from, to);
            }
        }
        for change in changes {
            if let Change::MessageAdded {
                target, message, ..
            } = &change
            {
                self.tell_gap(target, message.key.time_ms, message.is_heard());
            }
            self.events.push_back(Event::ModelChanged { change });
        }
    }

    /// Ask who is in a channel, in the richest form the server supports.
    ///
    /// WHOX carries the account, which a plain WHO does not, and the account is what tells a client
    /// that two nicks are the same person.
    fn request_who(&mut self, channel: &str) {
        let mut params = alloc::vec![channel.to_string()];
        if self.isupport.has("WHOX") {
            params.push(alloc::format!(
                "{},{}",
                session::WHOX_FIELDS,
                session::WHOX_TOKEN
            ));
        }
        self.pacer
            .queue_once(Lane::Who, Message::new("WHO", params));
        self.release_paced();
    }

    /// Apply a channel-bots announcement or a bot's command list, if the line carries one.
    ///
    /// Both ride on a bodiless TAGMSG, batched on connect and unbatched afterwards, and neither is
    /// a message: filing one as one would put an empty row in a conversation.
    #[cfg(feature = "obby")]
    pub(super) fn handle_bot_tags(&mut self, message: &Message) -> bool {
        use crate::extensions::{BOT_COMMANDS_TAG, BOT_INFO_TAG, BotInfo, decode_bot_commands};

        if let Some(payload) = message.tag(BOT_INFO_TAG) {
            // only the server announces bots, and a person's line always carries their username
            let is_from_a_person = message
                .source
                .as_ref()
                .is_some_and(|source| source.user.is_some());
            if is_from_a_person {
                return true;
            }
            let Some(info) = BotInfo::decode(payload) else {
                self.dropped_lines = self.dropped_lines.saturating_add(1);
                return true;
            };
            let nick = info.bot.nick.clone();
            let key = self.isupport.fold(&nick).into_string();
            if info.removed {
                self.bots.remove(&key);
            } else if self.bots.insert(key.clone(), info.bot) {
                // the announcement's own list goes through the same gate a bot's does, so a
                // self-registered bot cannot claim a privileged name by either route
                self.bots.set_commands(&key, info.commands);
            }
            self.events.push_back(Event::BotsChanged { nick });
            return true;
        }

        let Some(payload) = message.tag(BOT_COMMANDS_TAG) else {
            return false;
        };
        // anybody can send this tag, so we look at who sent it before we decode what it holds
        let Some(nick) = self.bot_behind(message) else {
            return true;
        };
        let Some(commands) = decode_bot_commands(payload) else {
            self.dropped_lines = self.dropped_lines.saturating_add(1);
            return true;
        };
        let key = self.isupport.fold(&nick);
        if self.bots.get(key.as_str()).is_none() {
            self.bots.insert(
                key.as_str().to_string(),
                crate::extensions::Bot {
                    nick: nick.clone(),
                    ..Default::default()
                },
            );
        }
        if self.bots.set_commands(key.as_str(), commands) {
            self.events.push_back(Event::BotsChanged { nick });
        }
        true
    }

    /// Who sent this line, when they can be a bot for the chat it is in.
    ///
    /// The server announced them as one, or it marks them as one in its user list. In a channel
    /// they also have to be there.
    #[cfg(feature = "obby")]
    fn bot_behind(&mut self, message: &Message) -> Option<String> {
        let nick = message.source.as_ref()?.name.clone();
        let who = self.isupport.fold(&nick);
        let chat = session::chat_of(&self.context(None), message)?;
        if chat.is_channel && self.model.member(&chat.key, &who).is_none() {
            return None;
        }
        let is_marked = self.model.person(&who).is_some_and(|person| person.bot);
        (is_marked || self.bots.get(who.as_str()).is_some()).then_some(nick)
    }

    /// Apply a `+typing` tag, if the line carries one.
    ///
    /// A typing indicator is not a message and must not appear as one. It also expires on its own,
    /// because the `done` that would clear it can be lost, and a client that waits for it shows
    /// someone typing forever.
    pub(super) fn handle_typing(&mut self, message: &Message) -> bool {
        let Some(state) = message.tag("+typing") else {
            return false;
        };
        let typing = state == "active";
        let Some(who) = message.source.as_ref().map(|source| source.name.clone()) else {
            return false;
        };
        let folded_who = self.isupport.fold(&who);
        // the server echoes what we type back to us, and to our other sessions
        if folded_who == self.our_key() {
            return true;
        }
        let Some(chat) = session::chat_of(&self.context(None), message) else {
            return false;
        };
        let (target, folded_target) = (chat.name, chat.key);

        let deadline = Deadline::Typing(
            folded_target.as_str().to_string(),
            folded_who.as_str().to_string(),
        );
        let changed = self.model.set_typing(&folded_target, folded_who, typing);
        if !typing {
            self.timers.clear(&deadline);
        } else if changed || self.timers.is_set(&deadline) {
            self.timers
                .set(deadline, self.monotonic_ms.saturating_add(TYPING_EXPIRY_MS));
        }

        if changed {
            self.events.push_back(Event::TypingChanged {
                target,
                nick: who,
                active: typing,
            });
        }
        true
    }

    /// Stop showing someone as typing once their indicator has gone stale.
    pub(super) fn expire_typing(&mut self, target: &str, who: &str) {
        let (target, who) = (
            obby_proto::CaseFolded::already_folded(target),
            obby_proto::CaseFolded::already_folded(who),
        );
        if self.model.set_typing(&target, who.clone(), false) {
            self.events.push_back(Event::TypingChanged {
                target: target.into_string(),
                nick: who.into_string(),
                active: false,
            });
        }
    }

    /// Apply `730` (online) and `731` (offline), each carrying a comma-separated target list.
    pub(super) fn handle_monitor(&mut self, message: &Message) {
        let online = message.is("730");
        let Some(list) = message.param(1) else { return };
        for target in monitor::split_targets(list) {
            // the list carries full masks, and only the nick identifies the person
            let nick = target.split('!').next().unwrap_or(&target).to_string();
            let folded = self.isupport.fold(&nick);
            if online {
                self.monitor.mark_online(folded);
            } else {
                self.monitor.mark_offline(&folded);
            }
            self.events
                .push_back(Event::PresenceChanged { nick, online });
        }
    }

    /// Apply `305` (we are back) or `306` (we are away), as the `AWAY` everybody else gets.
    pub(super) fn handle_own_away(&mut self, message: &Message) {
        let reason = self.away.clone().filter(|_| message.is("306"));
        // with `away-notify` some servers send us our own `AWAY` as well
        if reason == self.model.me.away {
            return;
        }
        let mut line = Message::new("AWAY", reason);
        line.source = Some(obby_proto::Source::parse(self.nick()));
        self.fold(&line, None);
    }

    /// Handle the server refusing a JOIN we wait for. False when the line is about something else.
    pub(super) fn handle_refused_join(&mut self, message: &Message) -> bool {
        let refused = refused_join(message).zip(refusal(message));
        let Some((channel, (code, text))) = refused else {
            return false;
        };
        let key = self.isupport.fold(channel);
        if !self.pending_joins.finish(&key) {
            return false;
        }
        let held = self.model.channel(&key).map(|channel| channel.name.clone());
        if held.is_some() && message.is(TOO_MANY_JOINS) {
            self.pending_joins.retry(key, self.monotonic_ms);
        }
        self.events.push_back(Event::ModelChanged {
            change: Change::ChannelParted {
                channel: held.unwrap_or_else(|| channel.to_string()),
                why: Parted::Refused { code, text },
            },
        });
        true
    }

    pub(super) fn handle_logged_in(&mut self, message: &Message) {
        let Some(account) = message.param(2) else {
            return;
        };
        self.model.me.account = Some(account.to_string());
        self.events.push_back(Event::LoggedIn {
            account: account.to_string(),
        });
        // during registration this waits for the welcome, which asks for the same markers
        if self.phase == Phase::Registered {
            self.sync_markers();
        }
    }

    /// Surface a `FAIL`, `WARN` or `NOTE`.
    ///
    /// The shape is `<command> <code> [context...] :<description>`, where the description is always
    /// last and everything between the code and it is context whose meaning depends on the code.
    /// Returns false when the line does not have the shape, so the caller still surfaces it raw.
    pub(super) fn handle_standard_reply(&mut self, severity: Severity, message: &Message) -> bool {
        let command = message.param(0).unwrap_or("*").to_string();
        let Some(code) = message.param(1).map(ToString::to_string) else {
            return false;
        };
        if message.is("FAIL") && command == "MARKREAD" {
            self.refuse_markers();
        }
        let text = message.trailing().unwrap_or_default().to_string();
        let context: Vec<String> = message
            .params
            .iter()
            .skip(2)
            .take(message.params.len().saturating_sub(3))
            .cloned()
            .collect();
        let account_required =
            code == "ACCOUNT_REQUIRED_TO_CONNECT" && self.phase != Phase::Registered;
        self.events.push_back(Event::ServerReply {
            severity,
            command: command.clone(),
            code,
            context: context.clone(),
            text,
        });
        if account_required {
            self.fail_login(SaslFailure::AccountRequired);
        } else if severity == Severity::Fail {
            self.request_failed(&command, &context);
        }
        true
    }
}

/// Put a message a server split across several lines back together.
///
/// The lines arrive as separate `PRIVMSG`s inside a `draft/multiline` batch, and a host that
/// treated them as separate messages would show one paragraph as several. A line tagged
/// `draft/multiline-concat` continues the one before it with nothing between them; every other
/// line starts a new line of the same message. The tags of the message itself, such as its id and
/// what it replies to, are on the line that opened the batch.
///
/// Returns how many lines were left out for the size of the message too.
fn join_multiline(lines: Vec<Message>, opening: &Tags) -> (Vec<Message>, u64) {
    let mut joined: Vec<Message> = Vec::new();
    let mut dropped = 0;
    let mut lines = lines.into_iter();
    while let Some(message) = lines.next() {
        // the tag carries no value, so its presence is the whole signal
        let continues = message.tags.contains(MULTILINE_CONCAT);
        let is_text = message.is("PRIVMSG") || message.is("NOTICE");
        let Some(previous) = joined.last_mut() else {
            joined.push(message);
            continue;
        };
        // a line of another kind inside the batch is not part of the text, so it stays whole
        if !is_text || !previous.is(&message.command) || previous.param(0) != message.param(0) {
            joined.push(message);
            continue;
        }
        let separator = if continues { "" } else { "\n" };
        let addition = alloc::string::String::from(message.param(1).unwrap_or_default());
        if let Some(text) = previous.params.get_mut(1) {
            if text.len() + separator.len() + addition.len() > MAX_JOINED_BYTES {
                dropped = 1 + lines.len() as u64;
                break;
            }
            text.push_str(separator);
            text.push_str(&addition);
        }
    }
    if let Some(first) = joined.first_mut() {
        for tag in opening.iter().filter(|tag| tag.key != "batch") {
            first.tags.set(tag.clone());
        }
    }
    (joined, dropped)
}

/// JOINs we sent and have not heard the outcome of, each held until a deadline so a JOIN the
/// server never answers stops holding the next one back.
#[derive(Debug, Default)]
pub(super) struct PendingJoins(BTreeMap<CaseFolded, PendingJoin>);

#[derive(Debug)]
struct PendingJoin {
    until_ms: u64,
    /// True when the server refused it for now, so we send it again at the deadline.
    is_retry: bool,
}

impl PendingJoins {
    pub(super) fn start(&mut self, channel: CaseFolded, now_ms: u64) {
        self.wait(channel, now_ms, false);
    }

    fn retry(&mut self, channel: CaseFolded, now_ms: u64) {
        self.wait(channel, now_ms, true);
    }

    fn wait(&mut self, channel: CaseFolded, now_ms: u64, is_retry: bool) {
        let until_ms = now_ms.saturating_add(ANSWER_TIMEOUT_MS);
        self.0.insert(channel, PendingJoin { until_ms, is_retry });
    }

    pub(super) fn is_pending(&self, channel: &CaseFolded) -> bool {
        self.0.get(channel).is_some_and(|join| !join.is_retry)
    }

    /// Stop waiting for a channel. True when we did wait for the server to answer.
    pub(super) fn finish(&mut self, channel: &CaseFolded) -> bool {
        self.0.remove(channel).is_some_and(|join| !join.is_retry)
    }

    /// Stop waiting for what is overdue, returning the channels to join again.
    pub(super) fn expire(&mut self, now_ms: u64) -> Vec<CaseFolded> {
        let due = crate::timer::drain_due(&mut self.0, now_ms, |join| join.until_ms);
        let retry = |(channel, join): (_, PendingJoin)| join.is_retry.then_some(channel);
        due.into_iter().filter_map(retry).collect()
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.0.values().map(|join| join.until_ms).min()
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// What a server says when we joined too many channels in a short time.
const TOO_MANY_JOINS: &str = "500";

/// The channel a server refused us, when this line can be a refusal of a JOIN.
fn refused_join(message: &Message) -> Option<&str> {
    const REFUSALS: [&str; 13] = [
        "403",
        "405",
        "470",
        "471",
        "473",
        "474",
        "475",
        "476",
        "477",
        "479",
        "489",
        TOO_MANY_JOINS,
        "520",
    ];
    if message.is("FAIL") && message.param(0) == Some("JOIN") {
        return message.param(2);
    }
    REFUSALS
        .contains(&message.command.as_str())
        .then(|| message.param(1))
        .flatten()
}
