//! How far we have read a chat, and what that leaves unread.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::ToString;

use obby_proto::CaseFolded;

use super::{Channel, ChatMessage, Conversation, MessageKey, MessageLog, Model};
use crate::session::ModelChange;

/// How far we have read a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum ReadMarker {
    /// The server has not said. Ask again before treating the chat as read or unread.
    #[default]
    NotTold,
    /// The server keeps a marker for us here and we never set it.
    NeverRead,
    /// We read everything up to this moment.
    At {
        /// Milliseconds since the Unix epoch.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        time_ms: u64,
    },
}

/// A channel or a private conversation, for the rules that are the same in both.
pub(crate) struct Chat<'a> {
    pub(crate) log: &'a mut MessageLog,
    unread: &'a mut u32,
    mentions: &'a mut u32,
    marker: &'a mut ReadMarker,
    is_channel: bool,
}

impl<'a> From<&'a mut Channel> for Chat<'a> {
    fn from(channel: &'a mut Channel) -> Self {
        Self {
            log: &mut channel.log,
            unread: &mut channel.unread,
            mentions: &mut channel.mentions,
            marker: &mut channel.read_marker,
            is_channel: true,
        }
    }
}

impl<'a> From<&'a mut Conversation> for Chat<'a> {
    fn from(query: &'a mut Conversation) -> Self {
        Self {
            log: &mut query.log,
            unread: &mut query.unread,
            mentions: &mut query.mentions,
            marker: &mut query.read_marker,
            is_channel: false,
        }
    }
}

impl Chat<'_> {
    /// Add a message and count it when it is unread, returning whether it was new.
    pub(crate) fn insert(&mut self, message: ChatMessage) -> bool {
        let is_unread = self.is_unread(&message);
        let mentions_us = message.mentions_me;
        let (dropped, is_counted) = self.change_log(|log| log.push(message));
        let Some(dropped) = dropped else {
            return false;
        };
        if is_counted {
            return true;
        }
        if is_unread {
            *self.unread = self.unread.saturating_add(1);
            *self.mentions = self.mentions.saturating_add(u32::from(mentions_us));
        }
        for old in dropped {
            if self.is_unread(&old) {
                *self.unread = self.unread.saturating_sub(1);
                *self.mentions = self.mentions.saturating_sub(u32::from(old.mentions_me));
            }
        }
        true
    }

    /// Take in the server's own copy of a message that a push brought.
    pub(crate) fn confirm(&mut self, name: &str, copy: &ChatMessage) -> Option<ModelChange> {
        let (was, message) = self.log.confirm(copy, self.is_channel)?;
        let message = message.clone();
        Some(self.replaced(name, was, message))
    }

    /// Hold one row for two lines of a message, when a push brought both.
    #[cfg(feature = "e2ee")]
    pub(crate) fn join_parts(&mut self, name: &str, part: &str, next: &str) -> Option<ModelChange> {
        let (was, message) = self.log.join_parts(part, next)?;
        let message = message.clone();
        Some(self.replaced(name, was, message))
    }

    fn replaced(&mut self, name: &str, key: MessageKey, message: ChatMessage) -> ModelChange {
        self.recount();
        ModelChange::MessageReplaced {
            target: name.to_string(),
            key,
            message: Box::new(message),
            unread: *self.unread,
            mentions: *self.mentions,
        }
    }

    /// Say when we came here, when we do not know yet, returning whether that changed the counts.
    pub(crate) fn starts(&mut self, at_ms: u64) -> bool {
        let held = self.unread();
        self.change_log(|log| log.starts(at_ms));
        self.unread() != held
    }

    /// When we last heard from this chat, remembering that we may have missed what came after, and
    /// whether that changed the counts.
    pub(crate) fn missed_from(&mut self, horizon_ms: u64, sure_ms: u64) -> (Option<u64>, bool) {
        let held = self.unread();
        let (after_ms, _) = self.change_log(|log| log.missed_from(horizon_ms, sure_ms));
        (after_ms, self.unread() != held)
    }

    /// Change the log, and count again when that moves the moment we came here, since it decides
    /// which messages of the history are news. Returns whether we counted.
    fn change_log<R>(&mut self, change: impl FnOnce(&mut MessageLog) -> R) -> (R, bool) {
        let start_ms = self.log.start_ms;
        let result = change(self.log);
        let is_moved = self.log.start_ms != start_ms;
        if is_moved {
            self.recount();
        }
        (result, is_moved)
    }

    /// Take in another chat that turned out to be this one.
    fn absorb(&mut self, log: MessageLog, marker: ReadMarker) {
        self.log.absorb(log);
        // the server keeps one marker, under the name both have now
        if marker != ReadMarker::NotTold {
            *self.marker = marker;
        }
        self.recount();
    }

    fn is_unread(&self, message: &ChatMessage) -> bool {
        if !message.is_said() || message.own || message.ignored || message.redacted.is_some() {
            return false;
        }
        match *self.marker {
            ReadMarker::At { time_ms } => message.key.time_ms > time_ms,
            ReadMarker::NeverRead if !self.is_channel => true,
            _ => !message.historical || self.log.is_since_we_came(message),
        }
    }

    /// Move the marker and count again, returning whether that changed it.
    ///
    /// It only ever moves forward, so an answer that was overtaken on its way changes nothing.
    pub(crate) fn move_marker(&mut self, marker: ReadMarker) -> bool {
        let is_forward = match (*self.marker, marker) {
            (ReadMarker::At { time_ms: held }, ReadMarker::At { time_ms }) => time_ms > held,
            (ReadMarker::At { .. }, _) => false,
            (held, marker) => held != marker,
        };
        if is_forward {
            *self.marker = marker;
            self.recount();
        }
        is_forward
    }

    /// Count the messages we hold again, returning whether that changed the counts.
    pub(crate) fn recount(&mut self) -> bool {
        let (mut unread, mut mentions) = (0, 0);
        for message in self.log.iter().filter(|message| self.is_unread(message)) {
            unread += 1;
            mentions += u32::from(message.mentions_me);
        }
        let is_changed = (*self.unread, *self.mentions) != (unread, mentions);
        *self.unread = unread;
        *self.mentions = mentions;
        is_changed
    }

    /// How far we have read, and how many messages and mentions that leaves.
    pub(crate) fn unread(&self) -> (ReadMarker, u32, u32) {
        (*self.marker, *self.unread, *self.mentions)
    }
}

/// File a chat under a name, together with the one that already has that name.
pub(super) fn file<C>(chats: &mut BTreeMap<CaseFolded, C>, key: CaseFolded, mut chat: C)
where
    for<'a> Chat<'a>: From<&'a mut C>,
{
    if let Some(mut held) = chats.remove(&key) {
        let Chat { log, marker, .. } = Chat::from(&mut held);
        Chat::from(&mut chat).absorb(core::mem::take(log), *marker);
    }
    chats.insert(key, chat);
}

impl Model {
    /// A chat we already hold, whichever kind it is.
    pub(crate) fn chat_mut(&mut self, key: &CaseFolded) -> Option<Chat<'_>> {
        match self.channels.get_mut(key) {
            Some(channel) => Some(channel.into()),
            None => self.conversations.get_mut(key).map(Into::into),
        }
    }
}
