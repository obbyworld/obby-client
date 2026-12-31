//! Putting a connection back where it was, whether the link dropped or the host just started.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, RawMessage};

use super::Client;
use super::commands::join_line;
use crate::model::{Chat, ChatMessage, ReadMarker};
use crate::monitor;
use crate::secret::Secret;

/// A chat a host stored and hands back to a new client.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
pub struct SavedTarget {
    /// The channel name or the nick.
    pub name: String,
    /// True for a channel, false for a private conversation.
    pub is_channel: bool,
    /// The key that lets us into the channel, when it has one.
    pub key: Option<Secret>,
    /// The channel's topic.
    pub topic: Option<String>,
    /// How far we read.
    pub read_marker: ReadMarker,
    /// The newest messages the host holds. We keep as many as the retention allows.
    pub messages: Vec<ChatMessage>,
}

impl Client {
    /// Hand a new client the chats a host stored, before it connects.
    ///
    /// They can be read right away, and once the client connects it joins the channels again and
    /// asks for what it missed. We count what is unread from the messages and the marker given
    /// here, so a host stores no count of its own.
    ///
    /// ```
    /// # use obby_client::{Client, Config, SavedTarget};
    /// let mut client = Client::new(Config::new("me"));
    /// client.restore(vec![SavedTarget {
    ///     name: "#obby".into(),
    ///     is_channel: true,
    ///     ..SavedTarget::default()
    /// }]);
    /// assert_eq!(client.targets()[0].name, "#obby");
    /// ```
    pub fn restore(&mut self, saved: Vec<SavedTarget>) {
        let ignored = self.model.attention.ignored(self.isupport.casemapping());
        for mut target in saved {
            for message in &mut target.messages {
                ignored.mark(message);
            }
            let key = self.isupport.fold(&target.name);
            let newest = target.messages.iter().map(|message| message.key).max();
            let newest_ms = newest.map_or(0, |key| key.time_ms);
            self.wall_clock.saw(newest_ms);
            for message in &target.messages {
                self.model.reserve_message_key(message.key);
            }
            let mut chat: Chat<'_> = if target.is_channel {
                if let Some(password) = target.key {
                    self.channel_keys.insert(key.clone(), password);
                }
                let channel = self.model.channel_or_insert(key, &target.name);
                channel.topic = target.topic;
                channel.into()
            } else {
                self.model.conversation_or_insert(key, &target.name).into()
            };
            chat.log.restore(target.messages);
            chat.move_marker(target.read_marker);
            chat.recount();
        }
        #[cfg(feature = "obby")]
        self.show_bots();
    }

    /// Put the connection back where it was.
    ///
    /// The model outlived the link, so the channels we were in are still here and we rejoin every
    /// one. On a first connection there are none and this does nothing.
    pub(super) fn resume(&mut self) {
        let watched = self.monitor.nicks();
        if !watched.is_empty() {
            let limit = self.isupport.number("MONITOR").unwrap_or(100) as usize;
            for chunk in monitor::batched(&watched, limit) {
                self.send_line(&RawMessage::new("MONITOR", ["+".to_string(), chunk]));
            }
        }

        if !self.metadata_subscriptions.is_empty() {
            let mut params = alloc::vec!["*".to_string(), "SUB".to_string()];
            params.extend(self.metadata_subscriptions.clone());
            self.send_line(&RawMessage::new("METADATA", params));
        }

        if let Some(message) = &self.away {
            self.send_line(&RawMessage::new("AWAY", [message.clone()]));
        }

        // a bouncer keeps us in our channels, and joining one that another of our clients left would
        // put them all back in it
        if self.config.bouncer_network.is_none() {
            let channels: Vec<_> = self.model.channels().map(|(key, _)| key.clone()).collect();
            for channel in channels {
                self.rejoin(channel);
            }
        }
        self.catch_up();
        self.sync_markers();
    }

    /// Join a channel we hold, with the key we have for it.
    pub(super) fn rejoin(&mut self, channel: CaseFolded) {
        if let Some(held) = self.model.channel(&channel) {
            let join = join_line(&held.name, self.channel_keys.get(&channel));
            (self.pending_joins).start(channel, self.goes_out_ms(&join));
            self.send_line(&join);
        }
    }
}
