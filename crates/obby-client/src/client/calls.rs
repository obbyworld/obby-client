//! The client's half of a call: it carries out what `call.rs` decides.

use obby_proto::{CaseFolded, Message, Tag};

use super::{Client, Phase};
use crate::call::{CallEnd, Calls, Effect, Surroundings};
use crate::timer::Deadline;
use crate::voice::{Frame, RTC_TAG, Signal};

#[cfg(test)]
mod tests;

impl Client {
    fn with_calls(&mut self, step: impl FnOnce(&mut Calls, &Surroundings<'_>)) {
        let around = Surroundings {
            isupport: &self.isupport,
            model: &self.model,
            unix_ms: self.latest_ms,
            registered: self.phase == Phase::Registered,
            has_calls: self.caps.has("obsidianirc/voice"),
            server_is_local: self
                .config
                .server_host
                .as_deref()
                .is_some_and(crate::turn::is_local),
        };
        step(&mut self.calls, &around);
        for effect in self.calls.take_effects() {
            match effect {
                Effect::Send { channel, json } => {
                    let mut line = Message::new("TAGMSG", [channel]);
                    line.tags.set(Tag::new(RTC_TAG, json));
                    self.send_line(&line);
                }
                Effect::Tell(event) => self.events.push_back(event),
            }
        }
        match self.calls.due(self.monotonic_ms) {
            Some(at) => self.timers.set(Deadline::Call, at),
            None => self.timers.clear(&Deadline::Call),
        }
    }

    pub(super) fn say_in_call(&mut self, channel: &str, signal: Signal) {
        self.with_calls(|calls, around| calls.say(channel, signal, around));
    }

    pub(super) fn want_call_offer(&mut self, channel: &CaseFolded) {
        self.with_calls(|calls, _| calls.request_offer(channel));
    }

    pub(super) fn end_call(&mut self, reason: CallEnd) {
        self.with_calls(|calls, _| calls.end(reason));
    }

    pub(super) fn tick_call(&mut self) {
        let now_ms = self.monotonic_ms;
        self.with_calls(|calls, _| calls.tick(now_ms));
    }

    pub(super) fn welcome_calls(&mut self, message: &Message) {
        self.with_calls(|calls, _| calls.welcomed(message));
    }

    pub(super) fn watch_call(&mut self, message: &Message) {
        if self.calls.room().is_some() {
            self.with_calls(|calls, around| calls.watch(message, around));
        }
    }

    /// Take in a signalling frame, if the line carries one.
    ///
    /// Signalling is never a message, so we consume even the frames we ignore: filing one would put
    /// an empty row in the conversation.
    pub(super) fn handle_rtc(&mut self, message: &Message) -> bool {
        let Some(payload) = message.tag(RTC_TAG) else {
            return false;
        };
        match Frame::from_json(payload) {
            Some(frame) => self.with_calls(|calls, around| calls.hear(message, frame, around)),
            None => self.dropped_lines = self.dropped_lines.saturating_add(1),
        }
        true
    }
}
