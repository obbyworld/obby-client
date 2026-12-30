//! What the host has not read yet.

use alloc::collections::VecDeque;

use super::Event;

const MAX_UNREAD: usize = 65_536;

#[derive(Default)]
pub(super) struct Events {
    unread: VecDeque<Event>,
    /// How many we dropped since the host last heard about it.
    lost: u64,
}

impl Events {
    /// Add an event. When the host falls too far behind we drop what it can read again, until it
    /// hears that it has to.
    pub(super) fn push_back(&mut self, event: Event) {
        let is_behind = self.lost > 0 || self.unread.len() >= MAX_UNREAD;
        if is_behind && can_read_again(&event) {
            self.lost = self.lost.saturating_add(1);
            return;
        }
        self.unread.push_back(event);
    }

    /// Add an event that says everything the last unread one like it says, and take that one away.
    pub(super) fn replace(&mut self, event: Event, is_like_it: impl Fn(&Event) -> bool) {
        if let Some(at) = self.unread.iter().rposition(is_like_it) {
            self.unread.remove(at);
        }
        self.push_back(event);
    }

    pub(super) fn pop_front(&mut self) -> Option<Event> {
        self.unread.pop_front().or_else(|| {
            let count = core::mem::take(&mut self.lost);
            (count > 0).then_some(Event::EventsLost { count })
        })
    }

    #[cfg(feature = "obby")]
    pub(super) fn back(&self) -> Option<&Event> {
        self.unread.back()
    }
}

impl Extend<Event> for Events {
    fn extend<I: IntoIterator<Item = Event>>(&mut self, events: I) {
        for event in events {
            self.push_back(event);
        }
    }
}

/// True for what a host finds in the model, the tokens or the watch list, and for lines the engine
/// does not act on. A server makes these in any number. Everything else tells the host to do
/// something, or how something it did ended, so we never drop that.
fn can_read_again(event: &Event) -> bool {
    matches!(
        event,
        Event::ModelChanged { .. }
            | Event::TypingChanged { .. }
            | Event::PresenceChanged { .. }
            | Event::IsupportToken { .. }
            | Event::RawLine { .. }
            | Event::TagMessage { .. }
    )
}
