//! What a registered connection hears: batches, tag-only messages, presence and standard replies.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, MessageTags, RawMessage};

use super::pacing::Lane;
use super::sending::refusal;
use super::{Client, ConnectionPhase, Event, Severity};
use crate::batch::{ClosedBatch, is_history};
use crate::monitor;
use crate::sasl::SaslFailure;
use crate::session::{self, ModelChange, Parted};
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
    #[cfg(feature = "obby")]
    crate::extensions::BOT_COMMANDS_CHANGED_TAG,
    #[cfg(feature = "obby")]
    crate::extensions::BOT_QUERY_TAG,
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
    pub(super) fn handle_batch(&mut self, message: &RawMessage) {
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
                self.settle_command(&label);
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
                    .set(obby_proto::MessageTag::new("batch", parent.clone()));
                self.batches.route(message);
            }
            return;
        }
        if is_history(&closed.kind)
            && let Some(target) = closed.params.first().cloned()
        {
            self.finish_page(&target, closed);
            return;
        }
        if closed.kind.eq_ignore_ascii_case(TARGETS_BATCH) {
            self.finish_targets(&closed);
            return;
        }
        #[cfg(feature = "obby")]
        if closed
            .kind
            .eq_ignore_ascii_case(crate::extensions::BOT_COMMANDS_BATCH)
        {
            closed.messages = crate::extensions::joined_commands(closed.messages);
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
            wall_clock: &mut self.wall_clock,
            history,
            pushed: false,
            #[cfg(feature = "obby")]
            bots: &self.bots,
            #[cfg(feature = "e2ee")]
            encryption: self.reading.take(),
        }
    }

    /// Whether the line about to be folded holds text that travelled encrypted, which we never
    /// repeat outside the message itself.
    #[cfg(feature = "e2ee")]
    pub(super) fn is_reading_private(&self) -> bool {
        let reading = self.reading.as_ref();
        reading.is_some_and(crate::model::MessageEncryption::hides_text)
    }

    /// Tell the host about a line the model has no place for.
    pub(super) fn surface_unmodelled(
        &mut self,
        message: &RawMessage,
        history: Option<&mut session::Page>,
    ) {
        let is_historical = history.is_some();
        if message.is("TAGMSG") {
            // these say what somebody is doing right now, so a replayed one is over
            if is_historical && LIVE_ONLY_TAGS.iter().any(|tag| message.tags.contains(tag)) {
                return;
            }
            let context = self.context(history);
            // our own invocation can hold a password, and only its bot has a use for it
            #[cfg(feature = "obby")]
            if message.tags.contains(crate::extensions::BOT_COMMAND_TAG)
                && session::is_ours(&context, message)
            {
                return;
            }
            if let Some(chat) = session::chat_of(&context, message) {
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
    pub(super) fn fold(&mut self, message: &RawMessage, sent: Option<u64>) {
        #[cfg(feature = "voice")]
        self.watch_call(message);
        for name in renamed_chat(message).into_iter().flatten() {
            self.stop_typing(&self.isupport.fold(name));
        }
        #[cfg(feature = "e2ee")]
        let is_private = self.is_reading_private();
        #[cfg(not(feature = "e2ee"))]
        let is_private = false;
        let Some(mut changes) = session::apply(&mut self.context(None), message) else {
            if !is_private {
                self.surface_unmodelled(message, None);
            }
            return;
        };
        for change in &mut changes {
            if let ModelChange::MessageAdded { send_id, .. } = change {
                *send_id = sent;
            }
            if let ModelChange::MessageAdded { target, .. }
            | ModelChange::MessageReplaced { target, .. } = change
                && !self.isupport.is_channel(target)
            {
                self.ask_marker(target);
            }
            // NAMES gives us nicks and prefixes and nothing else, so joining is when we go and ask
            // who these people actually are
            if let ModelChange::ChannelJoined { channel, .. } = change {
                self.pending_joins.finish(&self.isupport.fold(channel));
                self.request_who(channel);
                self.catch_up_pushed(channel);
            }
            if let ModelChange::ChannelRenamed { from, to } = change {
                self.follow_rename(from, to);
            }
        }
        #[cfg(feature = "e2ee")]
        if message.is("QUIT") || message.is("PART") || message.is("KICK") {
            self.lose_sight();
        }
        #[cfg(feature = "obby")]
        self.meet_bots(message, &changes);
        for change in changes {
            if let ModelChange::MessageAdded {
                target, message, ..
            }
            | ModelChange::MessageReplaced {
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
            .queue_once(Lane::Who, RawMessage::new("WHO", params));
        self.release_paced();
    }

    /// Apply a `+typing` tag, if the line carries one.
    ///
    /// A typing indicator is not a message and must not appear as one. It also expires on its own,
    /// because the `done` that would clear it can be lost, and a client that waits for it shows
    /// someone typing forever.
    pub(super) fn handle_typing(&mut self, message: &RawMessage) -> bool {
        let Some(state) = message.tag("+typing") else {
            return false;
        };
        let typing = state == "active";
        let Some(source) = message.source.as_ref() else {
            return false;
        };
        let who = source.name.clone();
        let folded_who = self.isupport.fold(&who);
        let (username, host) = (source.user.as_deref(), source.host.as_deref());
        let casemapping = self.isupport.casemapping();
        // the server echoes what we type back to us, and to our other sessions
        if folded_who == self.our_key()
            || (self.model.attention.ignored(casemapping)).matches(&who, username, host)
        {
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

    /// Show nobody as typing in a chat that gets another name, since their deadlines go by this one.
    pub(super) fn stop_typing(&mut self, chat: &CaseFolded) {
        let Some((name, typing)) = self.model.take_typing(chat) else {
            return;
        };
        for who in typing {
            let nick = who.into_string();
            self.timers
                .clear(&Deadline::Typing(chat.as_str().to_string(), nick.clone()));
            self.events.push_back(Event::TypingChanged {
                target: name.clone(),
                nick,
                active: false,
            });
        }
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
    pub(super) fn handle_monitor(&mut self, message: &RawMessage) {
        let online = message.is("730");
        let Some(list) = message.param(1) else { return };
        for target in monitor::split_targets(list) {
            // the list carries full masks, and only the nick identifies the person
            let nick = target.split('!').next().unwrap_or(&target).to_string();
            let folded = self.isupport.fold(&nick);
            if online {
                self.monitor.mark_online(folded, nick.clone());
            } else {
                self.monitor.mark_offline(&folded);
                self.forget_gone(&folded);
            }
            self.events
                .push_back(Event::PresenceChanged { nick, online });
        }
    }

    /// Nobody has this nick now, so whoever takes it is somebody else.
    pub(super) fn forget_gone(&mut self, who: &CaseFolded) {
        if self.model.forget_stranger(who) {
            let changes = self.context(None).person_changed(who).into_iter();
            let changes = changes.map(|change| Event::ModelChanged { change });
            self.events.extend(changes);
        }
    }

    /// `401 <client> <nick>`: nobody has it. True when that answers a `WHOIS`, which on some servers
    /// has no other end.
    pub(super) fn handle_absent(&mut self, message: &RawMessage) -> bool {
        let Some(nick) = message.param(1).filter(|_| message.is("401")) else {
            return false;
        };
        let who = self.isupport.fold(nick);
        let is_awaited = !self.sending.is_before_whois(&who) && self.model.forget_whois_of(&who);
        if is_awaited {
            let nick = nick.to_string();
            let change = ModelChange::WhoisReceived { nick, whois: None };
            self.events.push_back(Event::ModelChanged { change });
        }
        is_awaited
    }

    /// Apply `305` (we are back) or `306` (we are away), as the `AWAY` everybody else gets.
    pub(super) fn handle_own_away(&mut self, message: &RawMessage) {
        let reason = self.away.clone().filter(|_| message.is("306"));
        // with `away-notify` some servers send us our own `AWAY` as well
        if reason == self.model.me.away {
            return;
        }
        let mut line = RawMessage::new("AWAY", reason);
        line.source = Some(obby_proto::MessageSource::parse(self.nick()));
        self.fold(&line, None);
    }

    /// Handle the server refusing a JOIN we wait for. False when the line is about something else.
    pub(super) fn handle_refused_join(&mut self, message: &RawMessage) -> bool {
        let refused = refused_join(message).zip(refusal(message));
        let Some((channel, (code, text))) = refused else {
            return false;
        };
        let key = self.isupport.fold(channel);
        // a server lets us join a channel we are in, so this is about something else
        if self.is_member(&key) {
            return false;
        }
        if self.pending_joins.is_told(&key) {
            self.pending_joins.finish(&key);
            return true;
        }
        let behind = self.pending_joins.behind(&key);
        // the server takes fewer channels on a line than we thought, and left out the rest
        if message.is("407") && self.pending_joins.is_shared(&key) {
            for channel in core::iter::once(key).chain(behind) {
                if !self.is_member(&channel) && self.pending_joins.finish(&channel) {
                    self.rejoin(&[channel]);
                }
            }
            return true;
        }
        if !self.pending_joins.finish(&key) {
            return false;
        }
        let held = self.model.channel(&key).map(|channel| channel.name.clone());
        if held.is_some() && message.is(TOO_MANY_JOINS) {
            self.pending_joins.retry(key, self.monotonic_ms);
        }
        let forwarded_to = message
            .param(2)
            .filter(|next| message.is(FORWARDED) && self.isupport.is_channel(next));
        if let Some(next) = forwarded_to {
            let next = self.isupport.fold(next);
            if !self.is_member(&next) {
                self.pending_joins.start(next, self.monotonic_ms);
            }
        }
        let why = Parted::Refused {
            code,
            text,
            forwarded_to: forwarded_to.map(ToString::to_string),
        };
        // some servers say once that we are in too many channels, and leave the rest of the line out
        for channel in behind.into_iter().filter(|_| message.is("405")) {
            let held = self.model.channel(&channel);
            if let Some(name) = held.map(|held| held.name.clone())
                && !self.is_member(&channel)
                && self.pending_joins.tell(&channel, self.monotonic_ms)
            {
                self.events.push_back(kept_out(name, why.clone()));
            }
        }
        let name = held.unwrap_or_else(|| channel.to_string());
        self.events.push_back(kept_out(name, why));
        true
    }

    pub(super) fn handle_logged_in(&mut self, message: &RawMessage) {
        let Some(account) = message.param(2) else {
            return;
        };
        self.model.me.account = Some(account.to_string());
        self.events.push_back(Event::LoggedIn {
            account: account.to_string(),
        });
        // during registration this waits for the welcome, which asks for the same markers
        if self.phase == ConnectionPhase::Registered {
            self.sync_markers();
        }
    }

    /// Surface a `FAIL`, `WARN` or `NOTE`.
    ///
    /// The shape is `<command> <code> [context...] :<description>`, where the description is always
    /// last and everything between the code and it is context whose meaning depends on the code.
    /// Returns false when the line does not have the shape, so the caller still surfaces it raw.
    pub(super) fn handle_standard_reply(
        &mut self,
        severity: Severity,
        message: &RawMessage,
    ) -> bool {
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
            code == "ACCOUNT_REQUIRED_TO_CONNECT" && self.phase != ConnectionPhase::Registered;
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
fn join_multiline(lines: Vec<RawMessage>, opening: &MessageTags) -> (Vec<RawMessage>, u64) {
    let mut joined: Vec<RawMessage> = Vec::new();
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

#[derive(Debug, Default)]
struct PendingJoin {
    until_ms: u64,
    /// How many the server still has to answer. After a PART it answers the next one as well.
    unanswered: u32,
    /// True when we sent a PART after the last of them.
    is_leaving: bool,
    /// True when the server refused it for now, so we send it again at the deadline.
    is_retry: bool,
    /// True when we told the host that it is refused, before the server says so or instead of it.
    is_told: bool,
    /// True when it went out on a line with others.
    is_shared: bool,
    /// The channels that came after it on that line.
    behind: Vec<CaseFolded>,
}

fn kept_out(channel: String, why: Parted) -> Event {
    let change = ModelChange::ChannelParted { channel, why };
    Event::ModelChanged { change }
}

impl PendingJoins {
    pub(super) fn start(&mut self, channel: CaseFolded, now_ms: u64) {
        let join = self.renew(channel);
        join.until_ms = now_ms.saturating_add(ANSWER_TIMEOUT_MS);
        join.unanswered = join.unanswered.saturating_add(1);
        join.is_leaving = false;
    }

    /// The same for all the channels of one line.
    pub(super) fn start_line(&mut self, channels: &[CaseFolded], now_ms: u64) {
        let mut rest = channels;
        while let Some((channel, behind)) = rest.split_first() {
            self.start(channel.clone(), now_ms);
            if let Some(join) = self.0.get_mut(channel) {
                join.behind = behind.to_vec();
                join.is_shared = channels.len() > 1;
            }
            rest = behind;
        }
    }

    fn behind(&mut self, channel: &CaseFolded) -> Vec<CaseFolded> {
        let join = self.0.get_mut(channel);
        join.map(|join| core::mem::take(&mut join.behind))
            .unwrap_or_default()
    }

    /// Take a JOIN for refused. False when it is not open.
    fn tell(&mut self, channel: &CaseFolded, now_ms: u64) -> bool {
        let join = self.0.get_mut(channel);
        let Some(join) = join.filter(|join| join.unanswered > 0) else {
            return false;
        };
        *join = PendingJoin {
            until_ms: now_ms.saturating_add(ANSWER_TIMEOUT_MS),
            is_told: true,
            ..PendingJoin::default()
        };
        true
    }

    fn is_shared(&self, channel: &CaseFolded) -> bool {
        self.0.get(channel).is_some_and(|join| join.is_shared)
    }

    fn is_told(&self, channel: &CaseFolded) -> bool {
        self.0.get(channel).is_some_and(|join| join.is_told)
    }

    /// We sent a PART, so the next JOIN is a new one, also before the server takes us out.
    pub(super) fn leave(&mut self, channel: CaseFolded, now_ms: u64) {
        let join = self.renew(channel);
        if join.unanswered == 0 {
            join.until_ms = now_ms.saturating_add(ANSWER_TIMEOUT_MS);
        }
        join.is_leaving = true;
    }

    fn renew(&mut self, channel: CaseFolded) -> &mut PendingJoin {
        let join = self.0.entry(channel).or_default();
        if join.is_retry || join.is_told {
            *join = PendingJoin::default();
        }
        join
    }

    /// Give the server its time from now on, for a JOIN or a PART that waited its turn.
    pub(super) fn went_out(&mut self, channel: &CaseFolded, is_join: bool, now_ms: u64) {
        if let Some(join) = self.0.get_mut(channel)
            && !join.is_retry
            && (is_join || join.unanswered == 0)
        {
            join.until_ms = now_ms.saturating_add(ANSWER_TIMEOUT_MS);
        }
    }

    fn retry(&mut self, channel: CaseFolded, now_ms: u64) {
        let join = PendingJoin {
            until_ms: now_ms.saturating_add(ANSWER_TIMEOUT_MS),
            is_retry: true,
            ..PendingJoin::default()
        };
        self.0.insert(channel, join);
    }

    pub(super) fn is_pending(&self, channel: &CaseFolded) -> bool {
        self.0.get(channel).is_some_and(|join| join.unanswered > 0)
    }

    /// True while the server has to answer one, or we have to send one again.
    pub(super) fn is_any_open(&self) -> bool {
        let mut joins = self.0.values();
        joins.any(|join| join.unanswered > 0 || join.is_retry)
    }

    pub(super) fn is_leaving(&self, channel: &CaseFolded) -> bool {
        self.0.get(channel).is_some_and(|join| join.is_leaving)
    }

    /// Stop waiting for one answer. True when we did wait for the server to answer.
    pub(super) fn finish(&mut self, channel: &CaseFolded) -> bool {
        let Some(join) = self.0.get_mut(channel) else {
            return false;
        };
        let was_awaited = join.unanswered > 0;
        join.unanswered = join.unanswered.saturating_sub(1);
        if join.unanswered == 0 && !join.is_leaving {
            self.0.remove(channel);
        }
        was_awaited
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

/// The old and the new name of a chat, when this line gives one another name.
fn renamed_chat(message: &RawMessage) -> Option<[&str; 2]> {
    if message.is("NICK") {
        return Some([message.source.as_ref()?.name.as_str(), message.param(0)?]);
    }
    let is_rename = message.is("RENAME");
    is_rename
        .then(|| message.param(0).zip(message.param(1)))?
        .map(Into::into)
}

/// What a server says when we joined too many channels in a short time.
const TOO_MANY_JOINS: &str = "500";

/// What a server says when it puts us in another channel: `470 <client> <channel> <other channel>`.
const FORWARDED: &str = "470";

/// The channel a server refused us, when this line can be a refusal of a JOIN.
pub(super) fn refused_join(message: &RawMessage) -> Option<&str> {
    const REFUSALS: [&str; 14] = [
        "403",
        "405",
        "407",
        FORWARDED,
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
