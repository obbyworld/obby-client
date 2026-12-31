//! The client's half of a call: it carries out what `call.rs` decides.

use obby_proto::{CaseFolded, MessageTag, RawMessage};

use super::{Client, ConnectionPhase};
use crate::call::{CallEnd, Calls, Effect, Surroundings};
use crate::timer::Deadline;
use crate::voice::{Frame, RTC_TAG, VoiceSignal};

#[cfg(test)]
mod tests;

impl Client {
    fn with_calls(&mut self, step: impl FnOnce(&mut Calls, &Surroundings<'_>)) {
        let around = Surroundings {
            isupport: &self.isupport,
            model: &self.model,
            unix_ms: self.wall_clock.latest_ms(),
            registered: self.phase == ConnectionPhase::Registered,
            has_calls: self.caps.has("obsidianirc/voice"),
        };
        step(&mut self.calls, &around);
        for effect in self.calls.take_effects() {
            match effect {
                Effect::Send { channel, json } => {
                    let mut line = RawMessage::new("TAGMSG", [channel]);
                    line.tags.set(MessageTag::new(RTC_TAG, json));
                    self.write_counted(&line, false);
                }
                Effect::Tell(event) => self.events.push_back(event),
            }
        }
        match self.calls.due(self.monotonic_ms) {
            Some(at) => self.timers.set(Deadline::Call, at),
            None => self.timers.clear(&Deadline::Call),
        }
    }

    pub(super) fn say_in_call(&mut self, channel: &str, signal: VoiceSignal) {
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

    pub(super) fn welcome_calls(&mut self, message: &RawMessage) {
        self.with_calls(|calls, _| calls.welcomed(message));
    }

    pub(super) fn watch_call(&mut self, message: &RawMessage) {
        if self.calls.room().is_some() {
            self.with_calls(|calls, around| calls.watch(message, around));
        }
    }

    /// Take in a signalling frame, if the line carries one.
    ///
    /// Signalling is never a message, so we consume even the frames we ignore: filing one would put
    /// an empty row in the conversation.
    pub(super) fn handle_rtc(&mut self, message: &RawMessage) -> bool {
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
