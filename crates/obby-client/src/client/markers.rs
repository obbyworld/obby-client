//! Read markers: asking the server for ours, moving them, and keeping our own where it has none.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, RawMessage};

use super::pacing::Lane;
use super::{Client, ConnectionPhase, Event};
use crate::model::{MAX_CONVERSATIONS, ReadMarker};
use crate::session;

/// What we asked the server about read markers on this connection.
#[derive(Debug, Default)]
pub(super) struct Markers {
    asked: BTreeSet<CaseFolded>,
    /// The server refused one, and it would refuse the rest for the same reason.
    is_refused: bool,
    /// How far we read each chat that the server has not confirmed.
    unconfirmed: BTreeMap<String, u64>,
}

impl Markers {
    /// Start over for the next connection, keeping what no server has heard yet.
    pub(super) fn reset(&mut self) {
        self.asked.clear();
        self.is_refused = false;
    }
}

impl Client {
    /// True when the server keeps our markers, which it does for an account.
    fn server_keeps_markers(&self) -> bool {
        self.caps.has("draft/read-marker")
            && self.model.me.account.is_some()
            && !self.markers.is_refused
    }

    /// Move our marker at once, and tell the server until it confirms that.
    pub(super) fn set_marker(&mut self, target: &str, time_ms: u64) {
        let marker = ReadMarker::At { time_ms };
        let moved = session::move_marker(&mut self.context(None), target, marker);
        if moved.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        for change in moved.unwrap_or_default() {
            self.events.push_back(Event::ModelChanged { change });
        }
        let is_kept = self.server_keeps_markers();
        if is_kept || self.phase != ConnectionPhase::Registered {
            let unconfirmed = &mut self.markers.unconfirmed;
            unconfirmed.insert(target.to_string(), time_ms);
        }
        if is_kept {
            self.tell_marker(target, time_ms);
        }
    }

    fn tell_marker(&mut self, target: &str, time_ms: u64) {
        let time = alloc::format!("timestamp={}", obby_proto::format_server_time(time_ms));
        self.send_line(&RawMessage::new("MARKREAD", [target.to_string(), time]));
    }

    /// The server says how far we read a chat.
    pub(super) fn confirm_marker(&mut self, message: &RawMessage) {
        let time = message
            .param(1)
            .and_then(|at| at.strip_prefix("timestamp="));
        let time_ms = time.and_then(obby_proto::parse_server_time);
        if let (Some(target), Some(at_ms)) = (message.param(0), time_ms) {
            let key = self.isupport.fold(target);
            self.markers
                .unconfirmed
                .retain(|name, time_ms| *time_ms > at_ms || self.isupport.fold(name) != key);
        }
    }

    pub(super) fn rename_marker(&mut self, from: &str, to: &str) {
        let unconfirmed = &mut self.markers.unconfirmed;
        let key = self.isupport.fold(from);
        let name = unconfirmed
            .keys()
            .find(|name| self.isupport.fold(name) == key)
            .cloned();
        if let Some(time_ms) = name.and_then(|name| unconfirmed.remove(&name)) {
            unconfirmed.insert(to.to_string(), time_ms);
        }
    }

    /// Ask how far we have read a private conversation, once per connection.
    ///
    /// A server volunteers this for a channel when we join it, and never for a conversation.
    pub(super) fn ask_marker(&mut self, nick: &str) {
        let key = self.isupport.fold(nick);
        if !self.server_keeps_markers() || !self.markers.asked.insert(key) {
            return;
        }
        if self.markers.asked.len() > MAX_CONVERSATIONS {
            self.markers.asked.pop_first();
        }
        self.pacer
            .queue_once(Lane::Marker, RawMessage::new("MARKREAD", [nick]));
        self.catching_up.ask_more();
        self.release_paced();
    }

    /// Tell the server how far we read while it could not hear us, and ask again about our
    /// conversations, because we may have read them elsewhere.
    ///
    /// Nobody can have read further in one that we read to its end, so we ask about that one once
    /// something new comes.
    pub(super) fn sync_markers(&mut self) {
        if !self.server_keeps_markers() {
            return;
        }
        for (target, time_ms) in self.markers.unconfirmed.clone() {
            self.tell_marker(&target, time_ms);
        }
        let nicks: Vec<String> = self
            .model
            .conversations()
            .filter(|(_, query)| {
                query.read_marker == ReadMarker::NotTold || query.unread > 0 || query.log.is_empty()
            })
            .map(|(_, query)| query.nick.clone())
            .collect();
        for nick in nicks {
            self.ask_marker(&nick);
        }
    }

    pub(super) fn refuse_markers(&mut self) {
        self.markers.is_refused = true;
    }
}
