//! Putting a connection back where it was, and asking for what it missed.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

use super::Client;
use crate::monitor;
use crate::timer::{CATCH_UP_BURST, CATCH_UP_PACE_MS, Deadline};

impl Client {
    /// Put the connection back where it was.
    ///
    /// The model outlived the link, so the channels we were in are still here and we rejoin every
    /// one. On a first connection there are none and this does nothing.
    pub(super) fn resume(&mut self) {
        let rejoining: Vec<(String, Option<String>)> = self
            .model
            .channels()
            .map(|(_, channel)| {
                (
                    channel.name.clone(),
                    channel.log.last().and_then(|message| message.msgid.clone()),
                )
            })
            .collect();

        let watched: Vec<String> = self
            .monitor
            .watched()
            .map(|folded| folded.as_str().to_string())
            .collect();
        if !watched.is_empty() {
            let limit = self.isupport.number("MONITOR").unwrap_or(100) as usize;
            for chunk in monitor::batched(&watched, limit) {
                self.send_line(&Message::new("MONITOR", ["+".to_string(), chunk]));
            }
        }

        if !self.metadata_subscriptions.is_empty() {
            let mut params = alloc::vec!["*".to_string(), "SUB".to_string()];
            params.extend(self.metadata_subscriptions.clone());
            self.send_line(&Message::new("METADATA", params));
        }

        for (name, newest) in rejoining {
            // a bouncer keeps us in our channels, and joining one that another of our clients left
            // would put them all back in it
            if self.config.bouncer_network.is_none() {
                let folded = self.isupport.fold(&name);
                let key = self.channel_keys.get(&folded).cloned();
                self.pending_joins.start(folded, self.monotonic_ms);
                let join = match key {
                    Some(key) => Message::new("JOIN", [name.clone(), key]),
                    None => Message::new("JOIN", [name.clone()]),
                };
                self.send_line(&join);
            }
            // ask only for what happened while we were gone, rather than refetching a whole window
            // and leaning on dedup to sort it out
            if let (true, Some(msgid)) = (self.caps.has("draft/chathistory"), newest) {
                self.catch_up.push_back((name, msgid));
            }
        }
        self.send_catch_up(CATCH_UP_BURST);
        self.ask_markers();
    }

    /// Ask for the missed history of the next few channels, and schedule the rest.
    pub(super) fn send_catch_up(&mut self, count: usize) {
        for _ in 0..count {
            let Some((name, msgid)) = self.catch_up.pop_front() else {
                break;
            };
            self.send_catch_up_for(name, &msgid);
        }
        if self.catch_up.is_empty() {
            self.timers.clear(&Deadline::CatchUp);
        } else {
            self.timers.set(
                Deadline::CatchUp,
                self.monotonic_ms.saturating_add(CATCH_UP_PACE_MS),
            );
        }
    }

    fn send_catch_up_for(&mut self, name: String, msgid: &str) {
        let limit = self.history_limit(100);
        self.send_line(&Self::chathistory("AFTER", name, Some(msgid), limit));
    }

    /// Ask for a target's missed history now, when a reconnect still has it waiting.
    pub(super) fn send_catch_up_now(&mut self, target: &str) {
        let folded = self.isupport.fold(target);
        let waiting = self
            .catch_up
            .iter()
            .position(|(name, _)| self.isupport.fold(name) == folded);
        if let Some((name, msgid)) = waiting.and_then(|index| self.catch_up.remove(index)) {
            self.send_catch_up_for(name, &msgid);
        }
    }

    /// Caps a history request at the page size the server states as `CHATHISTORY=<n>`, where 0
    /// means no limit.
    pub(super) fn history_limit(&self, wanted: u16) -> u16 {
        match self.isupport.number("CHATHISTORY") {
            Some(most) if most > 0 => wanted.min(u16::try_from(most).unwrap_or(u16::MAX)),
            _ => wanted,
        }
    }

    /// Ask for a page of history on one side of a message we hold, or the newest page.
    pub(super) fn chathistory(
        selector: &str,
        target: String,
        msgid: Option<&str>,
        limit: u16,
    ) -> Message {
        let point = msgid.map_or_else(|| "*".to_string(), |msgid| alloc::format!("msgid={msgid}"));
        Message::new(
            "CHATHISTORY",
            [selector.to_string(), target, point, limit.to_string()],
        )
    }
}
