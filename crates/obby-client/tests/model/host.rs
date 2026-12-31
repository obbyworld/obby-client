//! What an app does with the events of the engine: it writes them to its store, and gives that back
//! when it starts again.

use crate::world::NAMES;
use obby_client::{
    ChatMessage, Event, HistoryPoint, HistoryRange, ModelChange, ReadMarker, SavedTarget,
};
use std::collections::BTreeMap;

/// Every chat, by its name.
#[derive(Default)]
pub(crate) struct Store {
    pub(crate) chats: BTreeMap<String, StoredChat>,
    pub(crate) caught_up_ms: Option<u64>,
}

#[derive(Default)]
pub(crate) struct StoredChat {
    pub(crate) messages: Vec<ChatMessage>,
    /// The first and the last moment at which something may be missing.
    pub(crate) gaps: Vec<(u64, u64)>,
    marker: ReadMarker,
    pub(crate) counts: (u32, u32),
}

impl Store {
    pub(crate) fn write(&mut self, event: Event) {
        match event {
            Event::ModelChanged { change } => self.change(change),
            Event::HistoryPage {
                target,
                messages,
                after_ms,
                before_ms,
                ..
            } => {
                let chat = self.chat(target);
                for message in messages {
                    chat.add(message);
                }
                chat.fill(after_ms, before_ms);
            }
            Event::HistoryGap {
                target,
                after_ms,
                before_ms,
            } => self.chat(target).gaps.push((after_ms, before_ms)),
            Event::CaughtUp { at_ms } => self.caught_up_ms = Some(at_ms),
            _ => {}
        }
    }

    fn chat(&mut self, name: String) -> &mut StoredChat {
        self.chats.entry(name).or_default()
    }

    fn change(&mut self, change: ModelChange) {
        match change {
            ModelChange::MessageAdded {
                target,
                message,
                unread,
                mentions,
                ..
            } => {
                let chat = self.chat(target);
                chat.add(*message);
                chat.counts = (unread, mentions);
            }
            ModelChange::MessageReplaced {
                target,
                key,
                message,
                unread,
                mentions,
            } => {
                let chat = self.chat(target);
                chat.messages.retain(|held| held.key != key);
                chat.add(*message);
                chat.counts = (unread, mentions);
            }
            ModelChange::ReadMarkerMoved {
                target,
                read_marker,
                unread,
                mentions,
            } => {
                let chat = self.chat(target);
                chat.marker = read_marker;
                chat.counts = (unread, mentions);
            }
            _ => {}
        }
    }

    /// The oldest gap of some chat, and what to ask for to fill it.
    pub(crate) fn gap(&self) -> Option<(String, HistoryRange)> {
        let gaps = |(name, chat): (&String, &StoredChat)| Some((name.clone(), *chat.gaps.first()?));
        let (name, (first_ms, last_ms)) = self.chats.iter().find_map(gaps)?;
        let moment = |time_ms| HistoryPoint {
            msgid: None,
            time_ms,
        };
        let range = HistoryRange::Between {
            from: moment(first_ms.saturating_sub(1)),
            to: moment(last_ms + 1),
        };
        Some((name, range))
    }

    /// Every channel, and everybody we have something of.
    pub(crate) fn saved(&self) -> Vec<SavedTarget> {
        let saved = |name: &&str| {
            let is_channel = name.starts_with('#');
            let chat = self.chats.get(*name);
            (is_channel || chat.is_some()).then(|| SavedTarget {
                name: (*name).to_string(),
                is_channel,
                read_marker: chat.map(|chat| chat.marker).unwrap_or_default(),
                messages: chat.map(|chat| chat.messages.clone()).unwrap_or_default(),
                ..SavedTarget::default()
            })
        };
        NAMES.iter().filter_map(saved).collect()
    }
}

impl StoredChat {
    /// Add a message unless we have it. The engine gives a message it knows the key it had.
    fn add(&mut self, message: ChatMessage) {
        let is_it = |held: &&mut ChatMessage| {
            held.key == message.key || (held.msgid.is_some() && held.msgid == message.msgid) || {
                (held.msgid.is_none() || message.msgid.is_none())
                    && (held.historical || message.historical)
                    && held.key.time_ms == message.key.time_ms
                    && held.sender == message.sender
                    && held.text == message.text
            }
        };
        match self.messages.iter_mut().find(is_it) {
            Some(held) if held.pushed && !message.pushed => *held = message,
            Some(held) => held.msgid = held.msgid.take().or(message.msgid),
            None => self.messages.push(message),
        }
    }

    pub(crate) fn is_in_a_gap(&self, time_ms: u64) -> bool {
        let mut gaps = self.gaps.iter();
        gaps.any(|(first_ms, last_ms)| (*first_ms..=*last_ms).contains(&time_ms))
    }

    /// Cut the stretch between these moments out of every gap.
    fn fill(&mut self, after_ms: u64, before_ms: u64) {
        let rest = |(first_ms, last_ms): (u64, u64)| {
            if before_ms <= first_ms || last_ms <= after_ms {
                return vec![(first_ms, last_ms)];
            }
            let mut rest = vec![(first_ms, after_ms), (before_ms, last_ms)];
            rest.retain(|(first_ms, last_ms)| first_ms <= last_ms);
            rest
        };
        self.gaps = self.gaps.drain(..).flat_map(rest).collect();
    }
}
