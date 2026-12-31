//! Taking in a line that a web push brought, with or without a connection.
//!
//! A push says that something happened and brings a part of it at most: a server cuts what is too
//! long, leaves out tags and sends one line of a long message. So the server's own copy has the last
//! word, and until it is here we still ask for everything since we last heard from the server itself.

use obby_proto::{RawMessage, parse_server_time};

use super::{Client, ConnectionPhase, Event, MAX_INBOUND_LINE, checks};
use crate::session::{self, ModelChange};

impl Client {
    pub(super) fn read_pushed(&mut self, line: &str) {
        let Some(mut line) = parsed(line) else {
            return;
        };
        if line.is("MARKREAD") {
            self.read_pushed_marker(&line);
            return;
        }
        let sender = line.source.as_ref().map_or("", |source| &source.name);
        if !checks::is_name(sender)
            || self.isupport.is_channel(sender)
            || self.isupport.casemapping().eq(sender, self.nick())
        {
            return;
        }
        if line.is("PRIVMSG") || line.is("NOTICE") {
            self.read_pushed_message(&mut line);
        } else if line.is("INVITE")
            && self.phase != ConnectionPhase::Registered
            && (line.param(1)).is_some_and(|name| self.isupport.is_channel(name))
        {
            self.handle_invite(&line);
        }
    }

    fn read_pushed_marker(&mut self, line: &RawMessage) {
        let time = line
            .param(1)
            .and_then(|at| at.strip_prefix("timestamp="))
            .and_then(parse_server_time);
        if time.is_some_and(|at_ms| at_ms <= self.wall_clock.horizon_ms()) {
            self.fold_pushed(line);
        }
    }

    fn read_pushed_message(&mut self, line: &mut RawMessage) {
        let horizon_ms = self.wall_clock.horizon_ms();
        let time = line.tag("time").and_then(parse_server_time);
        if time.is_none_or(|at_ms| at_ms > horizon_ms) {
            line.tags.remove("time");
        }
        let at_ms = self.context(None).stamp(line);
        let Some(chat) = session::chat_of(&self.context(None), line) else {
            return;
        };
        let is_forgotten = |until_ms| at_ms <= until_ms;
        if self.model.forgotten_ms(&chat.key).is_some_and(is_forgotten) {
            return;
        }
        if let Some(mut held) = self.model.chat_mut(&chat.key) {
            let oldest = held.log.iter().find(|message| !message.pushed);
            if oldest.is_some_and(|oldest| at_ms < oldest.key.time_ms) {
                return;
            }
            if self.phase != ConnectionPhase::Registered && held.missed_from(horizon_ms).1 {
                let change = session::read_marker_moved(chat.name, &held);
                self.events.push_back(Event::ModelChanged { change });
            }
        }
        #[cfg(feature = "e2ee")]
        let Some(line) = &self.close_pushed(line) else {
            return;
        };
        self.fold_pushed(line);
    }

    fn fold_pushed(&mut self, line: &RawMessage) {
        let mut context = self.context(None);
        context.pushed = true;
        for change in session::apply(&mut context, line).unwrap_or_default() {
            if let ModelChange::MessageAdded {
                target, message, ..
            } = &change
            {
                self.tell_gap(target, message.key.time_ms, message.is_heard());
            }
            self.events.push_back(Event::ModelChanged { change });
        }
    }
}

/// The one line a push holds, when it is one a server may send.
fn parsed(line: &str) -> Option<RawMessage> {
    let line = line.trim_end_matches(['\r', '\n']);
    let is_line = line.len() <= MAX_INBOUND_LINE && !line.contains(['\r', '\n', '\0']);
    RawMessage::parse(line).ok().filter(|_| is_line)
}
