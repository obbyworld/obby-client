//! Asking the server for history, for the host and for what we missed while we were away.
//!
//! Every request ends once: with its page, a refusal, a deadline or the end of the connection. A
//! server answers a request it has nothing for with an empty batch or a bare `ACK`, and both are an
//! empty page.
//!
//! Servers take the id of a message for its time, and then leave out what others said at that moment.
//! Some also keep messages in the order they arrived, which is not always the order of their times. So
//! we ask by time from a little past the place, and from the place itself only when that brings nothing
//! further.
//!
//! Each chat remembers since when we may have missed something, until a page says what that was. The
//! host hears of the gap right before the first message behind it, so whenever it stops, its store
//! says what is missing.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Isupport, MessageTag, RawMessage, parse_server_time};

use super::pacing::{Cost, Lane, Paced, Ticket};
use super::sending::refusal;
use super::{Client, ConnectionPhase, Event, SendFailure, checks};
use crate::batch::ClosedBatch;
use crate::command::{HistoryPoint, HistoryRange};
use crate::model::{Chat, ChatMessage, MessageLog};
use crate::session::{self, Page};

/// How many messages we ask for in each chat after a reconnect.
const CATCH_UP_LIMIT: u16 = 100;

/// How many requests may wait before we stop asking who else wrote to us.
const MAX_CATCHING_UP: usize = 1_000;

/// 9999-01-01, which is later than anything and still a time that servers read.
const FAR_AHEAD_MS: u64 = 253_370_764_800_000;

/// The tag on a page of history that holds everything there was to send.
const END_TAG: &str = "draft/chathistory-end";

/// How far the order in which a server keeps messages can be from the order of their times. Ergo takes
/// the time before the message waits for its turn, which takes less than a millisecond on an idle one.
const OUT_OF_ORDER_MS: u64 = 10;

/// Where the server starts to fill a page, so a full one is cut off at the other end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Oldest,
    Newest,
    Middle,
}

/// What we ask for, and the stretch of time that is, without the moments at its ends.
#[derive(Debug)]
struct Ask {
    selector: &'static str,
    points: Vec<HistoryPoint>,
    /// The places the host named, when we ask from a little past them.
    named: Vec<HistoryPoint>,
    start: Start,
    after_ms: u64,
    /// `u64::MAX` for everything up to now.
    before_ms: u64,
    /// We ask which of our channels have something new.
    is_about_channels: bool,
}

impl Ask {
    /// The newest messages since the last one we heard, and that one again, because another one can
    /// have the same time.
    fn since(heard_ms: u64) -> Self {
        let after_ms = heard_ms.saturating_sub(1);
        Self {
            points: alloc::vec![earlier(&moment(heard_ms))],
            after_ms,
            ..Self::from(&HistoryRange::Latest)
        }
    }

    /// The chats with something new since we last heard anything. Our own clock can be behind, so it
    /// says nothing about where the list ends.
    fn targets(heard_ms: u64) -> Self {
        let from = moment(heard_ms.saturating_sub(1));
        let to = moment(FAR_AHEAD_MS);
        Self {
            selector: "TARGETS",
            // a list can be full of chats of one moment, and from before it we would get it again
            points: alloc::vec![from.clone(), to.clone()],
            ..Self::from(&HistoryRange::Between { from, to })
        }
    }

    fn is_latest(&self) -> bool {
        self.selector == "LATEST"
    }

    /// True when we have to ask in another way, because all the page holds lies in the stretch we asked
    /// for only to be sure.
    fn is_stuck(&self, batch: &ClosedBatch, now_ms: u64) -> bool {
        let is_past = |line: &RawMessage| {
            let time_ms = said_ms(line, now_ms);
            match self.start {
                Start::Newest => time_ms < self.before_ms,
                Start::Oldest => self.after_ms < time_ms,
                Start::Middle => true,
            }
        };
        let is_new = |line: &RawMessage| is_past(line) && !self.names(line);
        !self.named.is_empty() && !batch.messages.iter().any(is_new)
    }

    /// True for the message the host asked from, which it has.
    fn names(&self, line: &RawMessage) -> bool {
        let msgid = line.tag("msgid");
        let mut points = self.points.iter().chain(&self.named);
        self.start != Start::Middle
            && msgid.is_some()
            && points.any(|point| point.msgid.as_deref() == msgid)
    }

    /// The stretch a page holds everything of, when it came at `now_ms`.
    fn covered(&self, batch: &ClosedBatch, is_full: bool, now_ms: u64) -> (u64, u64) {
        let (after_ms, before_ms) = (self.after_ms, self.before_ms.min(now_ms.saturating_add(1)));
        let Some((first_ms, last_ms)) = times(batch, now_ms) else {
            return (after_ms, before_ms);
        };
        // what a page leaves out can have the time of the last message we heard, one after `after_ms`
        let cut_ms = first_ms.max(after_ms.saturating_add(2));
        // we drop the oldest lines of a page that is too long for us
        let is_cut = batch.dropped > 0;
        match self.start {
            Start::Newest if is_full || is_cut => (cut_ms, before_ms),
            Start::Newest => (after_ms, before_ms),
            Start::Oldest => (
                if is_cut { cut_ms } else { after_ms },
                if is_full { last_ms } else { before_ms },
            ),
            Start::Middle => (first_ms.min(after_ms), last_ms.max(before_ms)),
        }
    }
}

impl From<&HistoryRange> for Ask {
    fn from(range: &HistoryRange) -> Self {
        let (selector, named, start, after_ms, before_ms) = match range {
            HistoryRange::Latest => ("LATEST", Vec::new(), Start::Newest, 0, u64::MAX),
            HistoryRange::Before { at } => {
                let points = alloc::vec![at.clone()];
                ("BEFORE", points, Start::Newest, 0, at.time_ms)
            }
            HistoryRange::After { at } => {
                let points = alloc::vec![at.clone()];
                ("AFTER", points, Start::Oldest, at.time_ms, u64::MAX)
            }
            HistoryRange::Around { at } => {
                let points = alloc::vec![at.clone()];
                ("AROUND", points, Start::Middle, at.time_ms, at.time_ms)
            }
            HistoryRange::Between { from, to } => {
                let start = if from.time_ms <= to.time_ms {
                    Start::Oldest
                } else {
                    Start::Newest
                };
                let points = alloc::vec![from.clone(), to.clone()];
                let after_ms = from.time_ms.min(to.time_ms);
                (
                    "BETWEEN",
                    points,
                    start,
                    after_ms,
                    from.time_ms.max(to.time_ms),
                )
            }
        };
        let points: Vec<HistoryPoint> = match (range, named.as_slice()) {
            (HistoryRange::Before { .. }, [at]) => alloc::vec![later(at)],
            (HistoryRange::After { .. }, [at]) => alloc::vec![earlier(at)],
            (_, [from, to]) if start == Start::Oldest => alloc::vec![earlier(from), later(to)],
            (_, [from, to]) => alloc::vec![later(from), earlier(to)],
            _ => named.clone(),
        };
        Self {
            selector,
            named: if points == named { Vec::new() } else { named },
            points,
            start,
            after_ms,
            before_ms,
            is_about_channels: false,
        }
    }
}

/// A moment a little before this place.
fn earlier(at: &HistoryPoint) -> HistoryPoint {
    match at.time_ms {
        0 => at.clone(),
        time_ms => moment(time_ms.saturating_sub(OUT_OF_ORDER_MS + 1)),
    }
}

/// A moment a little after this place.
fn later(at: &HistoryPoint) -> HistoryPoint {
    match at.time_ms {
        0 => at.clone(),
        time_ms => moment(time_ms.saturating_add(OUT_OF_ORDER_MS + 1)),
    }
}

fn moment(time_ms: u64) -> HistoryPoint {
    HistoryPoint {
        msgid: None,
        time_ms,
    }
}

/// A place in history, the way `CHATHISTORY` spells it.
fn point(at: &HistoryPoint, takes_ids: bool) -> String {
    match &at.msgid {
        Some(msgid) if takes_ids => alloc::format!("msgid={msgid}"),
        _ => alloc::format!("timestamp={}", obby_proto::format_server_time(at.time_ms)),
    }
}

fn said_ms(line: &RawMessage, now_ms: u64) -> u64 {
    let time = line.tag("time").and_then(parse_server_time);
    time.unwrap_or(now_ms)
}

/// The lines of a list of chats that name one.
fn targets_in(list: &ClosedBatch) -> impl Iterator<Item = &RawMessage> {
    let is_target = |line: &&RawMessage| line.is("CHATHISTORY") && line.param(0) == Some("TARGETS");
    list.messages.iter().filter(is_target).take(MAX_CATCHING_UP)
}

/// Stop missing anything in a chat, and close the gap the host knows of.
fn nothing_missed(log: &mut MessageLog, name: &str, before_ms: u64) -> Option<Event> {
    let missed = log.missed.take().filter(|missed| missed.is_open)?;
    Some(Event::HistoryPage {
        id: None,
        target: name.to_string(),
        messages: Vec::new(),
        edits: Vec::new(),
        is_empty: false,
        after_ms: missed.after_ms.saturating_sub(1),
        before_ms,
    })
}

/// When the first and the last line of a page were said.
fn times(batch: &ClosedBatch, now_ms: u64) -> Option<(u64, u64)> {
    let times = || batch.messages.iter().map(|line| said_ms(line, now_ms));
    times().min().zip(times().max())
}

/// One request the server has not answered.
#[derive(Debug)]
struct Request {
    serial: u64,
    /// The host's id, or `None` when we ask for ourselves.
    id: Option<u64>,
    /// The chat, or `None` when we ask which chats have something new.
    target: Option<String>,
    label: Option<String>,
    ask: Ask,
    /// What an earlier answer to the same question held.
    held: Vec<RawMessage>,
    limit: u16,
    /// Set once the request went out.
    deadline_ms: Option<u64>,
    /// What everything we sent by then cost.
    spent: Cost,
    /// The deadline passed. A server answers in order, so without labels the next answer about this
    /// chat is still for this request.
    is_given_up: bool,
}

impl Request {
    /// All the answers to this question held, without what the host has for sure.
    fn join(&mut self, lines: Vec<RawMessage>) -> Vec<RawMessage> {
        let mut held = core::mem::take(&mut self.held);
        let msgid = |line: &RawMessage| line.tag("msgid").map(ToString::to_string);
        let again: BTreeSet<String> = lines.iter().filter_map(msgid).collect();
        held.retain(|line| msgid(line).is_none_or(|msgid| !again.contains(&msgid)));
        let (first, last) = match self.ask.start {
            Start::Newest => (lines, held),
            Start::Oldest | Start::Middle => (held, lines),
        };
        let mut lines = first;
        lines.extend(last);
        lines.retain(|line| !self.ask.names(line));
        lines
    }
}

/// Every request the server has not answered. The ones that went out are in that order.
#[derive(Debug, Default)]
pub(super) struct History {
    requests: VecDeque<Request>,
    next_serial: u64,
    /// When we last heard anything before the link dropped, until we know who wrote to us since.
    pub(super) away_since_ms: Option<u64>,
}

impl History {
    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.requests
            .iter()
            .filter(|request| !request.is_given_up)
            .filter_map(|request| request.deadline_ms)
            .min()
    }

    /// True while a request of our own may still get its answer.
    pub(super) fn is_catching_up(&self) -> bool {
        let mut requests = self.requests.iter();
        requests.any(|request| request.id.is_none() && !request.is_given_up)
    }

    pub(super) fn went_out(&mut self, serial: u64, deadline_ms: u64, spent: Cost) {
        let at = self.requests.iter().position(|it| it.serial == serial);
        if let Some(mut request) = at.and_then(|at| self.requests.remove(at)) {
            request.deadline_ms = Some(deadline_ms);
            request.spent = spent;
            self.requests.push_back(request);
        }
    }

    /// Take the oldest request in flight that this describes.
    fn take(&mut self, is_it: impl Fn(&Request) -> bool) -> Option<Request> {
        let at = self
            .requests
            .iter()
            .position(|request| request.deadline_ms.is_some() && is_it(request))?;
        self.requests.remove(at)
    }

    /// Every chat we catch up with now. A page of the host that we gave up on has lost its id, and it
    /// says nothing about what came after it.
    pub(super) fn open(&self, isupport: &Isupport) -> BTreeSet<CaseFolded> {
        let is_ours = |request: &&Request| request.id.is_none() && !request.is_given_up;
        let ours = self.requests.iter().filter(is_ours);
        let names = ours.filter_map(|request| request.target.as_deref());
        names.map(|name| isupport.fold(name)).collect()
    }

    fn take_labelled(&mut self, label: &str) -> Option<Request> {
        self.take(|request| request.label.as_deref() == Some(label))
    }

    fn take_for(&mut self, target: &str, isupport: &Isupport) -> Option<Request> {
        let key = isupport.fold(target);
        self.take(|request| {
            let name = request.target.as_deref();
            name.is_some_and(|name| isupport.fold(name) == key)
        })
    }
}

impl Client {
    /// Ask for a page the host wants.
    pub(super) fn fetch_page(&mut self, id: u64, target: String, range: &HistoryRange, limit: u16) {
        let reason = if self.phase != ConnectionPhase::Registered {
            SendFailure::Disconnected
        } else if self.caps.has("draft/chathistory") {
            self.model.unforget(&self.isupport.fold(&target));
            self.ask_history(Some(id), Some(target), range.into(), Vec::new(), limit);
            return;
        } else {
            SendFailure::MissingCapability {
                capability: "draft/chathistory".to_string(),
            }
        };
        self.events
            .push_back(Event::HistoryFailed { id, target, reason });
    }

    /// How much of what we ask for the server serves at once.
    fn page_limit(&self, asked: u16) -> u16 {
        match self.isupport.number("CHATHISTORY") {
            // 0 means the server has no limit
            Some(most) if most > 0 => asked.min(u16::try_from(most).unwrap_or(u16::MAX)),
            _ => asked,
        }
    }

    fn ask_history(
        &mut self,
        id: Option<u64>,
        target: Option<String>,
        ask: Ask,
        held: Vec<RawMessage>,
        limit: u16,
    ) {
        let kinds = self.isupport.get("MSGREFTYPES").flatten();
        let takes_ids = kinds.is_none_or(|kinds| kinds.split(',').any(|kind| kind == "msgid"));
        let limit = self.page_limit(limit).max(1);
        let mut params = alloc::vec![ask.selector.to_string()];
        params.extend(target.clone());
        params.extend(ask.points.iter().map(|at| point(at, takes_ids)));
        if ask.points.is_empty() {
            params.push("*".to_string());
        }
        params.push(limit.to_string());
        let mut line = RawMessage::new("CHATHISTORY", params);
        let label = self.next_label();
        if let Some(label) = &label {
            line.tags.set(MessageTag::new("label", label.clone()));
        }
        if let (Some(_), Some(target)) = (id, &target) {
            self.join_before(target);
        }
        if id.is_none() {
            self.catching_up.ask_more();
        }
        let serial = self.history.next_serial;
        self.history.next_serial += 1;
        self.history.requests.push_back(Request {
            serial,
            id,
            target,
            label,
            ask,
            held,
            limit,
            deadline_ms: None,
            spent: Cost::default(),
            is_given_up: false,
        });
        self.pacer.queue(
            id.map_or(Lane::CatchUp, |_| Lane::History),
            Paced {
                lines: alloc::vec![line],
                ticket: Some(Ticket::History { serial }),
                is_answered: false,
            },
        );
        self.release_paced();
    }

    /// Remember since when we may have missed something in each chat, before we hear anything new.
    pub(super) fn note_missed(&mut self) {
        let horizon_ms = self.wall_clock.horizon_ms();
        let heard_ms = self.model.heard_ms();
        let sure_ms = if heard_ms > horizon_ms {
            0
        } else {
            heard_ms.saturating_sub(OUT_OF_ORDER_MS)
        };
        let mut recounted = Vec::new();
        for (_, channel) in self.model.channels_mut() {
            let name = channel.name.clone();
            let mut chat = Chat::from(channel);
            if chat.missed_from(horizon_ms, sure_ms).1 {
                recounted.push(session::read_marker_moved(name, &chat));
            }
        }
        for (_, query) in self.model.conversations_mut() {
            let name = query.nick.clone();
            let mut chat = Chat::from(query);
            if chat.missed_from(horizon_ms, 0).1 {
                recounted.push(session::read_marker_moved(name, &chat));
            }
        }
        let recounted = recounted.into_iter();
        self.events
            .extend(recounted.map(|change| Event::ModelChanged { change }));
        if self.caps.has("draft/chathistory") {
            let since_ms = self.history.away_since_ms;
            let since_ms = since_ms.filter(|at_ms| *at_ms <= horizon_ms);
            let heard_ms = self.model.heard_ms();
            self.history.away_since_ms = Some(since_ms.unwrap_or(heard_ms));
        }
    }

    /// Ask for what was said in each chat since we last heard from it.
    ///
    /// A page starts at the newest message, so when we missed more than one we get the part the
    /// user sees first and know that something is missing before it.
    ///
    /// A list of the channels saves us most of these questions. It cannot do that for the ones we heard
    /// from last, because it has only the time of the newest message, and the link can drop between two
    /// messages of one moment. The host hears of a gap there first, since we are sure of them once we
    /// start again from what it stored.
    pub(super) fn catch_up(&mut self) {
        if !self.caps.has("draft/chathistory") {
            return;
        }
        let logs = self.model.channels().map(|(_, channel)| channel);
        let missed = logs.filter_map(|it| Some((it.name.clone(), it.log.missed?)));
        let (sure, unsure): (Vec<_>, Vec<_>) = missed.partition(|(_, missed)| missed.is_sure);
        let latest_ms = self.wall_clock.latest_ms();
        for (name, _) in &unsure {
            self.tell_gap(name, latest_ms, false);
        }
        if let (2.., Some(oldest_ms)) = (sure.len(), sure.iter().map(|it| it.1.after_ms).min()) {
            for (name, missed) in unsure {
                self.catch_up_chat(name, missed.after_ms);
            }
            self.ask_targets(oldest_ms, true);
        } else {
            self.catch_up_channels(None);
        }
        // only the server knows who else wrote to us
        if let Some(since_ms) = self.history.away_since_ms {
            self.ask_targets(since_ms.saturating_sub(OUT_OF_ORDER_MS), false);
        }
    }

    fn ask_targets(&mut self, since_ms: u64, is_about_channels: bool) {
        let ask = Ask {
            is_about_channels,
            ..Ask::targets(since_ms)
        };
        self.ask_history(None, None, ask, Vec::new(), CATCH_UP_LIMIT);
    }

    pub(super) fn catch_up_chat(&mut self, name: String, heard_ms: u64) {
        let ask = Ask::since(heard_ms);
        self.ask_history(None, Some(name), ask, Vec::new(), CATCH_UP_LIMIT);
    }

    /// A server reads in order, so with this it read everything we sent before it too.
    fn note_answer(&mut self, request: Option<&Request>) {
        if let Some(request) = request {
            self.pacer.answered(request.spent, self.monotonic_ms);
        }
    }

    /// Take in which chats have something new.
    pub(super) fn finish_targets(&mut self, batch: &ClosedBatch) {
        let label = batch.tags.get("label");
        let is_it = |request: &Request| {
            request.target.is_none() && (label.is_none() || request.label.as_deref() == label)
        };
        let request = self.history.take(is_it);
        self.note_answer(request.as_ref());
        match request {
            Some(request) if request.ask.is_about_channels => {
                self.catch_up_channels(Some(batch));
            }
            Some(request) => self.catch_up_people(request.ask.after_ms, batch),
            None => {}
        }
    }

    /// Ask for what we missed in our channels, but for the ones this list has nothing new of.
    ///
    /// A list that names none of them tells us nothing, unless the server says that it is whole.
    fn catch_up_channels(&mut self, list: Option<&ClosedBatch>) {
        let lines = list.into_iter().flat_map(targets_in);
        let newest: BTreeMap<CaseFolded, Option<u64>> = lines
            .filter_map(|line| {
                let name = line
                    .param(1)
                    .filter(|name| self.isupport.is_channel(name))?;
                let at_ms = line.param(2).and_then(parse_server_time);
                Some((self.isupport.fold(name), at_ms))
            })
            .collect();
        let is_whole = list.is_some_and(|list| {
            !self.is_cut(list) && (list.tags.contains(END_TAG) || !newest.is_empty())
        });
        // a server that refused us shows us no history, but a bouncer leaves out the channels it reads
        // without us, or answers the list before the join
        let is_bouncer = self.config.bouncer_network.is_some();
        let before_ms = self.wall_clock.latest_ms().saturating_add(1);
        let open = self.history.open(&self.isupport);
        let us = self.our_key();
        let mut waiting = Vec::new();
        for (key, channel) in self.model.channels_mut() {
            let Some(missed) = channel.log.missed.filter(|_| !open.contains(key)) else {
                continue;
            };
            let is_in = channel.members.contains_key(&us);
            let is_quiet = match newest.get(key) {
                Some(at_ms) => at_ms.is_some_and(|at_ms| at_ms <= missed.after_ms),
                None => is_whole,
            };
            if is_quiet && is_in {
                let closed = nothing_missed(&mut channel.log, &channel.name, before_ms);
                self.events.extend(closed);
            } else if list.is_none() || is_in || is_bouncer || self.pending_joins.is_pending(key) {
                waiting.push((channel.name.clone(), missed.after_ms));
            }
        }
        for (name, after_ms) in waiting {
            self.catch_up_chat(name, after_ms);
        }
    }

    /// Catch up with everyone the server says wrote to us, or whom we wrote to from elsewhere.
    ///
    /// Nothing is missing from anyone who is not in the list, so a page without messages closes the
    /// gap the host knows of. A list that is cut off says nothing about who is not in it. Then we
    /// ask about everyone we hold as well, and for the rest of the list.
    fn catch_up_people(&mut self, asked_ms: u64, batch: &ClosedBatch) {
        let Some(since_ms) = self.history.away_since_ms else {
            return;
        };
        let is_first = asked_ms <= since_ms.saturating_sub(1);
        let is_whole = !self.is_cut(batch);
        let mut people: Vec<String> = targets_in(batch)
            .filter_map(|line| line.param(1))
            .filter(|name| checks::is_name(name) && !self.isupport.is_channel(name))
            .map(ToString::to_string)
            .collect();
        let named: BTreeSet<CaseFolded> =
            people.iter().map(|name| self.isupport.fold(name)).collect();
        let before_ms = self.wall_clock.latest_ms().saturating_add(1);
        for (key, query) in self.model.conversations_mut().filter(|_| is_first) {
            if named.contains(key) {
                continue;
            }
            if !is_whole {
                people.push(query.nick.clone());
                continue;
            }
            let closed = nothing_missed(&mut query.log, &query.nick, before_ms);
            self.events.extend(closed);
        }
        let mut open = self.history.open(&self.isupport);
        for name in people {
            let key = self.isupport.fold(&name);
            if open.contains(&key) {
                continue;
            }
            // the next connection asks about the others, because we stay away since the same moment
            if self.history.requests.len() >= MAX_CATCHING_UP {
                return;
            }
            let log = self.model.log_mut(&key);
            let after_ms = log.map_or(since_ms, |log| log.asked_since(since_ms));
            self.catch_up_chat(name, after_ms);
            open.insert(key);
        }
        if is_whole {
            self.history.away_since_ms = None;
            return;
        }
        let times = targets_in(batch).filter_map(|line| parse_server_time(line.param(2)?));
        // from a time that cannot be true we would get the same list again
        let horizon_ms = self.wall_clock.horizon_ms();
        if let Some(newest_ms) = times.filter(|at_ms| *at_ms <= horizon_ms).max()
            && newest_ms > asked_ms
            && self.history.requests.len() < MAX_CATCHING_UP
        {
            // a list can be full of chats of one moment, and then we have to go on behind it
            self.ask_targets(newest_ms.max(asked_ms.saturating_add(2)), false);
        }
    }

    /// Ask for a channel by its new name, and take answers under it.
    pub(super) fn rename_history(&mut self, from: &str, to: &str) {
        let key = self.isupport.fold(from);
        for request in &mut self.history.requests {
            let name = request.target.as_mut();
            if let Some(name) = name.filter(|name| self.isupport.fold(name) == key) {
                *name = to.to_string();
                self.pacer.rename_history(request.serial, to);
            }
        }
    }

    /// True when a list of chats does not name all of them.
    fn is_cut(&self, list: &ClosedBatch) -> bool {
        list.dropped > 0 || self.is_full(list, CATCH_UP_LIMIT)
    }

    /// True when the server may have more than it sent, because the answer reaches the limit.
    fn is_full(&self, batch: &ClosedBatch, limit: u16) -> bool {
        let received = batch.dropped.saturating_add(batch.messages.len() as u64);
        // on a new connection we ask before the server states its limit, so it counts here
        !batch.tags.contains(END_TAG) && received >= self.page_limit(limit).into()
    }

    /// Take in a page, the answer to a request or something a server replays unasked.
    pub(super) fn finish_page(&mut self, target: &str, batch: ClosedBatch) {
        let label = batch.tags.get("label");
        let mut request = match label {
            Some(label) => self.history.take_labelled(label),
            None => self.history.take_for(target, &self.isupport),
        };
        self.note_answer(request.as_ref());
        let latest_ms = self.wall_clock.latest_ms();
        let is_stuck =
            |request: &mut Request| !request.is_given_up && request.ask.is_stuck(&batch, latest_ms);
        if let Some(request) = request.take_if(is_stuck) {
            self.ask_further(request, batch);
            return;
        }
        // a label we do not know is one we stopped waiting for
        let is_latest = request
            .as_ref()
            .map_or(label.is_none(), |request| request.ask.is_latest());

        let (after_ms, before_ms) = match &request {
            Some(request) => {
                let is_full = self.is_full(&batch, request.limit);
                request.ask.covered(&batch, is_full, latest_ms)
            }
            None => times(&batch, latest_ms).unwrap_or_default(),
        };
        let is_empty = batch.messages.is_empty();
        let lines = match &mut request {
            Some(request) => request.join(batch.messages),
            None => batch.messages,
        };

        let key = self.isupport.fold(target);
        let mut page = self.read_page(target, &key, &lines);
        let mut is_wanted = !page.messages.is_empty();
        if let Some(forgotten_ms) = self.model.forgotten_ms(&key) {
            let is_new = |message: &ChatMessage| message.key.time_ms > forgotten_ms;
            is_wanted = page.messages.iter().any(is_new);
            if request.as_ref().is_none_or(|request| request.id.is_none()) {
                page.messages.retain(is_new);
            }
        }
        let mut is_counted = false;
        if is_latest && is_wanted && !self.isupport.is_channel(target) {
            let query = self.model.conversation_or_insert(key.clone(), target);
            if let Some(request) = request.as_ref().filter(|request| request.id.is_none()) {
                is_counted = Chat::from(query).starts(request.ask.after_ms);
            }
            self.ask_marker(target);
            #[cfg(feature = "obby")]
            self.show_bot(key.as_str(), false);
        }
        let name = session::name_of(&self.context(None), target);
        if is_latest && request.is_some() {
            self.tell_gap(&name, after_ms, true);
            if let Some(log) = self.model.log_mut(&key) {
                log.missed = None;
            }
        }
        let mut changed = None;
        if let Some(mut chat) = self.model.chat_mut(&key) {
            // an older page is of no use here, since we drop the oldest messages first
            let oldest = chat.log.first().map(|held| held.key);
            for message in &page.messages {
                if is_latest || oldest.is_some_and(|oldest| message.key > oldest) {
                    chat.log.insert(message.clone());
                }
            }
            if chat.recount() || is_counted {
                changed = Some(session::read_marker_moved(name.clone(), &chat));
            }
        }

        self.events.push_back(Event::HistoryPage {
            id: request.and_then(|request| request.id),
            target: name,
            messages: page.messages,
            edits: page.edits,
            is_empty,
            after_ms,
            before_ms,
        });
        if let Some(change) = changed {
            self.events.push_back(Event::ModelChanged { change });
        }
    }

    fn read_page(&mut self, target: &str, key: &CaseFolded, lines: &[RawMessage]) -> Page {
        let mut page = Page::new(target, key.clone());
        let mut rest = lines;
        while let Some((line, later)) = rest.split_first() {
            rest = later;
            #[cfg(feature = "e2ee")]
            let Some(line) = &self.open_replayed(target, line, later) else {
                continue;
            };
            #[cfg(feature = "e2ee")]
            let is_private = self.is_reading_private();
            #[cfg(not(feature = "e2ee"))]
            let is_private = false;
            let Some(changes) = session::apply(&mut self.context(Some(&mut page)), line) else {
                if !is_private {
                    self.surface_unmodelled(line, Some(&mut page));
                }
                continue;
            };
            for change in changes {
                self.events.push_back(Event::ModelChanged { change });
            }
        }
        page
    }

    /// Ask the same again for more, and once that is no use for what lies past the message itself.
    fn ask_further(&mut self, request: Request, batch: ClosedBatch) {
        let is_full = self.is_full(&batch, request.limit);
        let Request {
            id,
            target,
            mut ask,
            limit,
            ..
        } = request;
        let more = self.page_limit(limit.saturating_mul(2));
        if is_full && limit < more {
            self.ask_history(id, target, ask, Vec::new(), more);
        } else {
            ask.points = core::mem::take(&mut ask.named);
            self.ask_history(id, target, ask, batch.messages, limit);
        }
    }

    /// Tell the host what is missing in front of a message at this moment, unless it knows.
    pub(super) fn tell_gap(&mut self, target: &str, before_ms: u64, is_heard: bool) {
        let log = self.model.log_mut(&self.isupport.fold(target));
        let gap = log.and_then(|log| log.gap_before(before_ms, is_heard));
        if let Some((after_ms, before_ms)) = gap {
            self.events.push_back(Event::HistoryGap {
                target: target.to_string(),
                after_ms,
                before_ms,
            });
        }
    }

    /// The server finished answering a label and sent no page, so it had nothing.
    pub(super) fn settle_empty_history(&mut self, label: &str) {
        let mut nothing = ClosedBatch::default();
        nothing.tags.set(MessageTag::new("label", label));
        let is_it = |request: &&Request| request.label.as_deref() == Some(label);
        match self.history.requests.iter().find(is_it) {
            Some(Request {
                target: Some(target),
                ..
            }) => {
                let target = target.clone();
                self.finish_page(&target, nothing);
            }
            Some(_) => self.finish_targets(&nothing),
            None => {}
        }
    }

    /// End the request this line refuses. True when there was one, and then the host hears about it
    /// as the end of that request.
    pub(super) fn settle_refused_history(&mut self, message: &RawMessage) -> bool {
        let Some((code, text)) = refusal(message) else {
            return false;
        };
        let request = if let Some(label) = message.tag("label") {
            self.history.take_labelled(label)
        } else if message.is("FAIL") && message.param(0) == Some("CHATHISTORY") {
            // a server names what it refuses, but not always and not always in the same place
            let context = message.params.get(2..).unwrap_or_default();
            context
                .iter()
                .find_map(|name| self.history.take_for(name, &self.isupport))
                .or_else(|| {
                    self.history
                        .take(|request| context.iter().any(|name| name == request.ask.selector))
                })
                .or_else(|| self.history.take(|_| true))
        } else {
            None
        };
        self.note_answer(request.as_ref());
        let Some(mut request) = request else {
            return false;
        };
        self.fail_history(&mut request, SendFailure::Refused { code, text });
        true
    }

    pub(super) fn expire_history(&mut self) {
        let now_ms = self.monotonic_ms;
        for at in 0..self.history.requests.len() {
            let is_overdue = |request: &mut Request| {
                !request.is_given_up && request.deadline_ms.is_some_and(|due| due <= now_ms)
            };
            let requests = &mut self.history.requests;
            if requests.get_mut(at).is_some_and(is_overdue)
                && let Some(mut request) = requests.remove(at)
            {
                self.fail_history(&mut request, SendFailure::Unanswered);
                request.is_given_up = true;
                self.history.requests.insert(at, request);
            }
        }
    }

    /// End every request, because nothing will answer any of them now.
    pub(super) fn abandon_history(&mut self) {
        while let Some(mut request) = self.history.requests.pop_front() {
            self.fail_history(&mut request, SendFailure::Disconnected);
        }
    }

    fn fail_history(&mut self, request: &mut Request, reason: SendFailure) {
        let is_connected = reason != SendFailure::Disconnected;
        if request.ask.is_about_channels && is_connected && !request.is_given_up {
            self.catch_up_channels(None);
        }
        let Some(target) = request.target.clone().filter(|_| !request.is_given_up) else {
            return;
        };
        if let Some(id) = request.id.take() {
            self.events
                .push_back(Event::HistoryFailed { id, target, reason });
        } else if !self.isupport.is_channel(&target) {
            // the next connection finds a person again only when it looks as far back as we did
            let since_ms = request.ask.after_ms.saturating_add(1);
            let held_ms = (self.history.away_since_ms).unwrap_or_else(|| self.model.heard_ms());
            self.history.away_since_ms = Some(held_ms.min(since_ms));
        }
    }
}
