//! Asking the server for history, for the host and for what we missed while we were away.
//!
//! Every request ends once: with its page, a refusal, a deadline or the end of the connection. A
//! server answers a request it has nothing for with an empty batch or a bare `ACK`, and both are an
//! empty page.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{Isupport, Message, Tag, parse_server_time};

use super::pacing::{Lane, Paced, Ticket};
use super::sending::refusal;
use super::{Client, Event, Phase, SendFailure, checks};
use crate::command::{At, HistoryRange};
use crate::session::{self, Page};

/// How many messages we ask for in each chat after a reconnect.
const CATCH_UP_LIMIT: u16 = 100;

/// How far ahead of ours a server's clock may run.
const CLOCK_SKEW_MS: u64 = 24 * 60 * 60 * 1_000;

/// One request the server has not answered.
#[derive(Debug)]
struct Request {
    serial: u64,
    /// The host's id, or `None` when we ask for ourselves.
    id: Option<u64>,
    /// The chat, or `None` when we ask who wrote to us.
    target: Option<String>,
    label: Option<String>,
    is_latest: bool,
    limit: u16,
    /// Set once the request went out.
    deadline_ms: Option<u64>,
}

/// Every request the server has not answered, oldest first.
#[derive(Debug, Default)]
pub(super) struct History {
    requests: VecDeque<Request>,
    next_serial: u64,
    /// When we last heard anything before the link dropped, until we know who wrote to us since.
    away_since_ms: Option<u64>,
}

impl History {
    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.requests
            .iter()
            .filter_map(|request| request.deadline_ms)
            .min()
    }

    pub(super) fn went_out(&mut self, serial: u64, deadline_ms: u64) {
        let is_it = |request: &&mut Request| request.serial == serial;
        if let Some(request) = self.requests.iter_mut().find(is_it) {
            request.deadline_ms = Some(deadline_ms);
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

    fn take_labelled(&mut self, label: Option<&str>) -> Option<Request> {
        label.and_then(|label| self.take(|request| request.label.as_deref() == Some(label)))
    }

    fn take_for(&mut self, target: &str, isupport: &Isupport) -> Option<Request> {
        let key = isupport.fold(target);
        self.take(|request| {
            let name = request.target.as_deref();
            name.is_some_and(|name| isupport.fold(name) == key)
        })
    }
}

/// A place in history, the way `CHATHISTORY` spells it.
fn point(at: &At) -> String {
    match at {
        At::Msgid { msgid } => alloc::format!("msgid={msgid}"),
        At::Time { time_ms } => {
            alloc::format!("timestamp={}", obby_proto::format_server_time(*time_ms))
        }
    }
}

impl Client {
    /// Ask for a page the host wants.
    pub(super) fn fetch_page(&mut self, id: u64, target: String, range: &HistoryRange, limit: u16) {
        let reason = if self.phase != Phase::Registered {
            SendFailure::Disconnected
        } else if self.caps.has("draft/chathistory") {
            let (selector, points) = match range {
                HistoryRange::Latest => ("LATEST", alloc::vec!["*".to_string()]),
                HistoryRange::Before { at } => ("BEFORE", alloc::vec![point(at)]),
                HistoryRange::After { at } => ("AFTER", alloc::vec![point(at)]),
                HistoryRange::Around { at } => ("AROUND", alloc::vec![point(at)]),
                HistoryRange::Between { from, to } => {
                    ("BETWEEN", alloc::vec![point(from), point(to)])
                }
            };
            self.ask_history(Some(id), Some(target), selector, points, limit);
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
        selector: &str,
        points: Vec<String>,
        limit: u16,
    ) {
        let limit = self.page_limit(limit).max(1);
        let mut params = alloc::vec![selector.to_string()];
        params.extend(target.clone());
        params.extend(points);
        params.push(limit.to_string());
        let mut line = Message::new("CHATHISTORY", params);
        let label = self
            .caps
            .has("labeled-response")
            .then(|| self.labels.generate());
        if let Some(label) = &label {
            line.tags.set(Tag::new("label", label.clone()));
        }
        let serial = self.history.next_serial;
        self.history.next_serial += 1;
        self.history.requests.push_back(Request {
            serial,
            id,
            target,
            label,
            is_latest: selector == "LATEST",
            limit,
            deadline_ms: None,
        });
        self.pacer.queue(
            id.map_or(Lane::CatchUp, |_| Lane::History),
            Paced {
                lines: alloc::vec![line],
                ticket: Some(Ticket::History { serial }),
            },
        );
        self.release_paced();
    }

    /// Ask for what was said in each chat since we last heard from it.
    ///
    /// A page starts at the newest message, so when we missed more than one we get the part the
    /// user sees first and know that something is missing before it.
    pub(super) fn catch_up(&mut self) {
        if !self.caps.has("draft/chathistory") {
            return;
        }
        let mut channels = Vec::new();
        for (_, channel) in self.model.channels_mut() {
            if let Some(at) = channel.log.missed_from() {
                channels.push((channel.name.clone(), at));
            }
        }
        for (_, query) in self.model.conversations_mut() {
            query.log.missed_from();
        }
        for (name, at) in channels {
            self.catch_up_chat(name, &at);
        }

        // only the server knows who else wrote to us
        let Some(newest_ms) = self.model.newest_ms() else {
            return;
        };
        let since = At::Time {
            time_ms: *self.history.away_since_ms.get_or_insert(newest_ms),
        };
        let until = At::Time {
            time_ms: self.latest_ms.saturating_add(CLOCK_SKEW_MS),
        };
        let window = alloc::vec![point(&since), point(&until)];
        self.ask_history(None, None, "TARGETS", window, CATCH_UP_LIMIT);
    }

    fn catch_up_chat(&mut self, name: String, from: &At) {
        let from = alloc::vec![point(from)];
        self.ask_history(None, Some(name), "LATEST", from, CATCH_UP_LIMIT);
    }

    /// Catch up with everyone the server says wrote to us, or whom we wrote to from elsewhere.
    pub(super) fn catch_up_people(&mut self, lines: &[Message]) {
        let Some(request) = self.history.take(|request| request.target.is_none()) else {
            return;
        };
        let Some(since_ms) = self.history.away_since_ms.take() else {
            return;
        };
        let people: Vec<String> = lines
            .iter()
            .filter(|line| line.is("CHATHISTORY") && line.param(0) == Some("TARGETS"))
            .filter_map(|line| line.param(1))
            .filter(|name| checks::is_name(name) && !self.isupport.is_channel(name))
            .take(request.limit.into())
            .map(ToString::to_string)
            .collect();
        for (key, query) in self.model.conversations_mut() {
            if !people.iter().any(|name| self.isupport.fold(name) == *key) {
                query.log.missed_after = None;
            }
        }
        for name in people {
            let log = self.model.log_mut(&self.isupport.fold(&name));
            let from = log
                .and_then(crate::model::MessageLog::missed_from)
                .unwrap_or(At::Time { time_ms: since_ms });
            self.catch_up_chat(name, &from);
        }
    }

    /// Take in a page, the answer to a request or something a server replays unasked.
    pub(super) fn finish_page(
        &mut self,
        target: &str,
        label: Option<&str>,
        is_end: bool,
        lines: &[Message],
    ) {
        let request = self
            .history
            .take_labelled(label)
            .or_else(|| self.history.take_for(target, &self.isupport));
        let is_latest = request.as_ref().is_none_or(|request| request.is_latest);
        // on a new connection we ask before the server states its limit, so we apply it here again
        let is_full = !is_end
            && request
                .as_ref()
                .is_some_and(|request| lines.len() >= self.page_limit(request.limit).into());

        let key = self.isupport.fold(target);
        let mut page = Page::new(target, key.clone());
        for line in lines {
            let Some(changes) = session::apply(&mut self.context(Some(&mut page)), line) else {
                self.surface_unmodelled(line, Some(&mut page));
                continue;
            };
            for change in changes {
                self.events.push_back(Event::ModelChanged { change });
            }
        }
        if is_latest && !page.messages.is_empty() && !self.isupport.is_channel(target) {
            self.model.conversation_or_insert(key.clone(), target);
            self.ask_marker(target);
        }
        let name = session::name_of(&self.context(None), target);
        let mut changed = None;
        let mut gap = None;
        if let Some(mut chat) = self.model.chat_mut(&key) {
            if is_latest {
                for message in &page.messages {
                    chat.log.insert(message.clone());
                }
            }
            if is_latest && request.is_some() {
                let first_ms = lines
                    .first()
                    .and_then(|line| parse_server_time(line.tag("time")?));
                gap = chat
                    .log
                    .missed_after
                    .take()
                    .zip(first_ms.filter(|_| is_full));
            }
            if chat.recount() {
                changed = Some(session::read_marker_moved(name.clone(), &chat));
            }
        }

        self.events.push_back(Event::HistoryPage {
            id: request.and_then(|request| request.id),
            target: name.clone(),
            messages: page.messages,
            edits: page.edits,
            is_empty: lines.is_empty(),
        });
        if let Some(change) = changed {
            self.events.push_back(Event::ModelChanged { change });
        }
        if let Some((after, before_ms)) = gap {
            self.report_gap(name, after.time_ms, before_ms);
        }
    }

    fn report_gap(&mut self, target: String, after_ms: u64, before_ms: u64) {
        if after_ms < before_ms {
            self.events.push_back(Event::HistoryGap {
                target,
                after_ms,
                before_ms,
            });
        }
    }

    /// The server finished answering a label and sent no page, so it had nothing.
    pub(super) fn settle_empty_history(&mut self, label: &str) {
        let is_it = |request: &&Request| request.label.as_deref() == Some(label);
        match self.history.requests.iter().find(is_it) {
            Some(Request {
                target: Some(target),
                ..
            }) => {
                let target = target.clone();
                self.finish_page(&target, Some(label), true, &[]);
            }
            Some(_) => self.catch_up_people(&[]),
            None => {}
        }
    }

    /// End the request this line refuses. True when there was one, and then the host hears about it
    /// as the end of that request.
    pub(super) fn settle_refused_history(&mut self, message: &Message) -> bool {
        let Some((code, text)) = refusal(message) else {
            return false;
        };
        let mut request = self.history.take_labelled(message.tag("label"));
        if request.is_none() && message.is("FAIL") && message.param(0) == Some("CHATHISTORY") {
            // a server names what it refuses, but not always and not always in the same place
            request = message
                .params
                .iter()
                .skip(2)
                .find_map(|name| self.history.take_for(name, &self.isupport))
                .or_else(|| self.history.take(|_| true));
        }
        let Some(request) = request else {
            return false;
        };
        self.fail_history(request, SendFailure::Refused { code, text });
        true
    }

    pub(super) fn expire_history(&mut self) {
        let now_ms = self.monotonic_ms;
        while let Some(request) = self
            .history
            .take(|request| request.deadline_ms.is_some_and(|due| due <= now_ms))
        {
            self.fail_history(request, SendFailure::Unanswered);
        }
    }

    /// End every request, because nothing will answer any of them now.
    pub(super) fn abandon_history(&mut self) {
        while let Some(request) = self.history.requests.pop_front() {
            // the next connection asks for what we missed all over again
            if request.id.is_some() {
                self.fail_history(request, SendFailure::Disconnected);
            }
        }
    }

    fn fail_history(&mut self, request: Request, reason: SendFailure) {
        let Some(target) = request.target else {
            return;
        };
        if let Some(id) = request.id {
            self.events
                .push_back(Event::HistoryFailed { id, target, reason });
            return;
        }
        let Some(log) = self.model.log_mut(&self.isupport.fold(&target)) else {
            return;
        };
        if let Some(after) = log.missed_after.take() {
            let next = log.iter().find(|message| message.key > after);
            let before_ms = next.map_or(self.latest_ms, |message| message.key.time_ms);
            self.report_gap(target, after.time_ms, before_ms);
        }
    }
}
