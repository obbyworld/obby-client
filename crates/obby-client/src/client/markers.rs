//! Read markers: asking the server for ours, moving them, and keeping our own where it has none.

use alloc::collections::BTreeSet;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Message};

use super::Client;
use super::Event;
use super::pacing::{Lane, Paced};
use crate::model::ReadMarker;
use crate::session;

/// What we asked the server about read markers on this connection.
#[derive(Debug, Default)]
pub(super) struct Markers {
    asked: BTreeSet<CaseFolded>,
    /// The server refused one, and it would refuse the rest for the same reason.
    is_refused: bool,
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
        }
    }

    /// Ask how far we have read a private conversation, once per connection.
    ///
    /// A server volunteers this for a channel when we join it, and never for a conversation.
    pub(super) fn ask_marker(&mut self, nick: &str) {
        let key = self.isupport.fold(nick);
        // a dot is in the name of a server and never in a nick, and nobody keeps those up to date
        let is_server = nick.contains('.');
        if is_server || !self.server_keeps_markers() || !self.markers.asked.insert(key) {
            return;
        }
        self.pacer.queue(
            Lane::Marker,
            Paced {
                lines: alloc::vec![Message::new("MARKREAD", [nick])],
                part: None,
            },
        );
        self.release_paced();
    }

    /// Ask again about every conversation we hold, because we may have read them elsewhere.
    pub(super) fn ask_markers(&mut self) {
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
