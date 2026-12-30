//! How far we have read a chat, and what that leaves unread.

use alloc::collections::BTreeMap;

use obby_proto::CaseFolded;

use super::{Channel, ChatMessage, Conversation, MessageLog, Model};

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
    /// When we joined, for a channel. Nothing said before it was ever news to us.
    joined_ms: Option<u64>,
}

impl<'a> From<&'a mut Channel> for Chat<'a> {
    fn from(channel: &'a mut Channel) -> Self {
        Self {
            log: &mut channel.log,
            unread: &mut channel.unread,
            mentions: &mut channel.mentions,
            marker: &mut channel.read_marker,
            joined_ms: Some(channel.joined_ms),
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
            joined_ms: None,
        }
    }
}

impl Chat<'_> {
    /// Add a message and count it when it is unread, returning whether it was new.
    pub(crate) fn insert(&mut self, message: ChatMessage) -> bool {
        let is_unread = self.is_unread(&message);
        let mentions_us = message.mentions_me;
        let Some(dropped) = self.log.push(message) else {
            return false;
        };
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
        if !message.is_said() || message.own || message.redacted.is_some() {
            return false;
        }
        match (*self.marker, self.joined_ms) {
            (ReadMarker::At { time_ms }, _) => message.key.time_ms > time_ms,
            // what we missed while we were away is news, and what was said before we came is not
            (_, Some(joined_ms)) => {
                !message.historical || (joined_ms > 0 && message.key.time_ms > joined_ms)
            }
            (ReadMarker::NeverRead, None) => true,
            (ReadMarker::NotTold, None) => !message.historical,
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
