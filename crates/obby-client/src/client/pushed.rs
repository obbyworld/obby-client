//! Taking in a line that a web push brought, with or without a connection.
//!
//! A push says that something happened and brings a part of it at most: a server cuts what is too
//! long, leaves out tags and sends one line of a long message. So the server's own copy has the last
//! word, and until it is here we still ask for everything since we last heard from the server itself.

use obby_proto::{RawMessage, parse_server_time};

use super::{Client, ConnectionPhase, Event, MAX_INBOUND_LINE, checks};
use crate::model::{Channel, MessageLog, ReadMarker};
use crate::session::{self, ModelChange};

/// How far our clock can be behind the server's before we cut a marker that is right.
const SLOW_CLOCK_MS: u64 = 60_000;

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
        if !checks::is_name(sender) || self.isupport.is_channel(sender) || self.is_us(sender) {
            return;
        }
        if line.is("PRIVMSG") || line.is("NOTICE") {
            self.read_pushed_message(&mut line);
        } else if line.is("INVITE")
            && (line.param(0)).is_some_and(|nick| self.is_us(nick))
            && self.phase != ConnectionPhase::Registered
            && (line.param(1)).is_some_and(|name| self.isupport.is_channel(name))
        {
            self.handle_invite(&line);
        }
    }

    fn is_us(&self, nick: &str) -> bool {
        self.isupport.casemapping().eq(nick, self.nick())
    }

    fn is_person(&self, name: &str) -> bool {
        let mut ends = name.char_indices().filter_map(|(at, _)| name.get(at..));
        checks::is_name(name) && !ends.any(|end| self.isupport.is_channel(end))
    }

    /// Move our marker, but not past now, because what comes later would never count.
    fn read_pushed_marker(&mut self, line: &RawMessage) {
        let target = line.param(0).unwrap_or_default();
        let time = line
            .param(1)
            .and_then(|at| at.strip_prefix("timestamp="))
            .and_then(parse_server_time);
        let log = self.model.log(&self.isupport.fold(target));
        let newest_ms = log.and_then(MessageLog::last).map(|it| it.key.time_ms);
        let now_ms = self.wall_clock.latest_ms().max(newest_ms.unwrap_or(0));
        let time = time.filter(|at_ms| now_ms > 0 && *at_ms <= self.wall_clock.horizon_ms());
        let Some(at_ms) = time else {
            return;
        };
        let read_marker = ReadMarker::At {
            time_ms: at_ms.min(now_ms.saturating_add(SLOW_CLOCK_MS)),
        };
        let moved = session::move_marker(&mut self.context(None), target, read_marker);
        let moved = moved.unwrap_or_else(|| {
            // the host can hold messages of theirs, and show one, that we do not have
            let unheld = self
                .is_person(target)
                .then(|| ModelChange::ReadMarkerMoved {
                    target: target.into(),
                    read_marker,
                    unread: 0,
                    mentions: 0,
                });
            unheld.into_iter().collect()
        });
        let moved = moved.into_iter();
        self.events
            .extend(moved.map(|change| Event::ModelChanged { change }));
    }

    fn read_pushed_message(&mut self, line: &mut RawMessage) {
        let horizon_ms = self.wall_clock.horizon_ms();
        let time = line.tag("time").and_then(parse_server_time);
        let target = line.param(0).unwrap_or_default();
        let is_for_us = self.isupport.is_channel(target) || self.is_person(target);
        let Some(at_ms) = time.filter(|at_ms| is_for_us && *at_ms <= horizon_ms) else {
            return;
        };
        let Some(chat) = session::chat_of(&self.context(None), line) else {
            return;
        };
        let is_forgotten = |until_ms| at_ms <= until_ms;
        if self.model.forgotten_ms(&chat.key).is_some_and(is_forgotten) {
            return;
        }
        if let Some(mut held) = self.model.chat_mut(&chat.key) {
            let oldest = held.log.iter().find(|message| !message.pushed);
            if oldest.is_some_and(|oldest| at_ms <= oldest.key.time_ms) {
                return;
            }
            if self.phase != ConnectionPhase::Registered && held.missed_from(horizon_ms, 0).1 {
                let change = session::read_marker_moved(chat.name.clone(), &held);
                self.events.push_back(Event::ModelChanged { change });
            }
        }
        #[cfg(feature = "e2ee")]
        let Some(line) = &self.close_pushed(line) else {
            return;
        };
        self.fold_pushed(line);
        let us = self.our_key();
        let is_in = |channel: &Channel| channel.members.contains_key(&us);
        // until we are in the channel, or know who wrote to us, catching up still has to ask, and an
        // answer from before that would hide the rest
        let is_covered = if chat.is_channel {
            !self.model.channel(&chat.key).is_some_and(is_in)
        } else {
            self.history.away_since_ms.is_some()
        };
        // we caught up before this chat began, so we have to ask what else was said in it
        if self.phase == ConnectionPhase::Registered
            && let Some(log) = self.model.log_mut(&chat.key)
            && log.missed.is_none_or(|missed| at_ms < missed.after_ms)
            && log.iter().all(|message| message.pushed)
            && let Some(after_ms) = log.missed_from(horizon_ms, 0)
            && self.caps.has("draft/chathistory")
            && !is_covered
        {
            self.catch_up_chat(chat.name, after_ms);
        }
    }

    /// Ask what else was said in a channel we are in now, when we hold only what pushes brought.
    pub(super) fn catch_up_pushed(&mut self, channel: &str) {
        let key = self.isupport.fold(channel);
        let log = self.model.log(&key);
        let log = log.filter(|log| log.iter().all(|message| message.pushed));
        if let Some(missed) = log.and_then(|log| log.missed)
            && self.caps.has("draft/chathistory")
            && !self.history.open(&self.isupport).contains(&key)
        {
            self.catch_up_chat(channel.into(), missed.after_ms);
        }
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
                if self.phase == ConnectionPhase::Registered && !self.isupport.is_channel(target) {
                    self.ask_marker(target);
                }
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
