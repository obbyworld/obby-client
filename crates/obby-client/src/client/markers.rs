//! Read markers: asking the server for ours, moving them, and keeping our own where it has none.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Message};

use super::pacing::Lane;
use super::{Client, Event, Phase};
use crate::model::ReadMarker;
use crate::session;

/// What we asked the server about read markers on this connection.
#[derive(Debug, Default)]
pub(super) struct Markers {
    asked: BTreeSet<CaseFolded>,
    /// The server refused one, and it would refuse the rest for the same reason.
    is_refused: bool,
    /// How far we read each chat while there was no server to tell.
    unsent: BTreeMap<String, u64>,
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

    pub(super) fn set_marker(&mut self, target: &str, time_ms: u64) {
        if self.server_keeps_markers() {
            let time = alloc::format!("timestamp={}", obby_proto::format_server_time(time_ms));
            self.send_line_labeled(&Message::new("MARKREAD", [target.to_string(), time]));
            return;
        }
        let marker = ReadMarker::At { time_ms };
        let moved = session::move_marker(&mut self.context(None), target, marker);
        for change in moved.unwrap_or_default() {
            self.events.push_back(Event::ModelChanged { change });
            if self.phase != Phase::Registered {
                self.markers.unsent.insert(target.to_string(), time_ms);
            }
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
        let line = Message::new("MARKREAD", [nick]);
        self.pacer.queue(Lane::Marker, line.into());
        self.release_paced();
    }

    /// Tell the server how far we read while it could not hear us, and ask again about every
    /// conversation we hold, because we may have read them elsewhere.
    pub(super) fn sync_markers(&mut self) {
        if !self.server_keeps_markers() {
            return;
        }
        for (target, time_ms) in core::mem::take(&mut self.markers.unsent) {
            self.set_marker(&target, time_ms);
        }
        let nicks: Vec<String> = self
            .model
            .conversations()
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
