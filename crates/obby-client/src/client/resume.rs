//! Putting a connection back where it was, whether the link dropped or the host just started.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, RawMessage};

use super::Client;
use crate::model::{Chat, ChatMessage, ReadMarker};
use crate::monitor;
use crate::secret::Secret;

/// How many channels we join on a line where the server does not say how many it takes. Servers read a
/// list there all the same, and this is the lowest limit one has unless an admin changes it.
const UNSTATED_JOINS: u32 = 4;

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
    /// `caught_up_ms` is the `at_ms` of the last [`Event::CaughtUp`](crate::Event::CaughtUp) the host
    /// got, from which on we ask who wrote to us. Without one we go by the newest message.
    ///
    /// ```
    /// # use obby_client::{Client, Config, SavedTarget};
    /// let mut client = Client::new(Config::new("me"));
    /// let obby = SavedTarget {
    ///     name: "#obby".into(),
    ///     is_channel: true,
    ///     ..SavedTarget::default()
    /// };
    /// client.restore(vec![obby], None);
    /// assert_eq!(client.targets()[0].name, "#obby");
    /// ```
    pub fn restore(&mut self, saved: Vec<SavedTarget>, caught_up_ms: Option<u64>) {
        self.history.away_since_ms = caught_up_ms.filter(|at_ms| *at_ms > 0);
        let ignored = self.model.attention.ignored(self.isupport.casemapping());
        for mut target in saved {
            for message in &mut target.messages {
                ignored.mark(message);
            }
            let key = self.isupport.fold(&target.name);
            let heard = target.messages.iter().filter(|message| !message.pushed);
            let newest_ms = heard.map(|message| message.key.time_ms).max();
            self.wall_clock.saw(newest_ms.unwrap_or(0));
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

    /// Ask again for everything a server forgets when a connection ends, but for our channels.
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

        self.note_missed();
    }

    /// Join every channel we hold and are not in, on as few lines as the server takes.
    pub(super) fn rejoin_all(&mut self) {
        let most = self.isupport.targmax("JOIN").unwrap_or(UNSTATED_JOINS) as usize;
        let channels = self.model.channels().map(|(channel, _)| channel.clone());
        let mut channels: Vec<_> = channels.filter(|it| !self.is_member(it)).collect();
        // a server gives the first key to the first channel
        channels.sort_by_key(|channel| self.key_of(channel).is_none());
        let mut line = Vec::new();
        for channel in channels {
            line.push(channel.clone());
            if line.len() > most || !self.fits(&self.rejoin_line(&line)) {
                line.pop();
                self.rejoin(&line);
                line = alloc::vec![channel];
            }
        }
        self.rejoin(&line);
    }

    /// Join channels we hold on one line, with the keys we have for them.
    pub(super) fn rejoin(&mut self, channels: &[CaseFolded]) {
        if channels.iter().all(|it| self.model.channel(it).is_none()) {
            return;
        }
        let line = self.rejoin_line(channels);
        self.pending_joins
            .start_line(channels, self.goes_out_ms(&line));
        self.send_line(&line);
    }

    fn rejoin_line(&self, channels: &[CaseFolded]) -> RawMessage {
        let held = channels.iter().filter_map(|it| self.model.channel(it));
        let names: Vec<_> = held.map(|channel| channel.name.as_str()).collect();
        let keys = channels.iter().filter_map(|it| self.key_of(it));
        let keys: Vec<_> = keys.map(Secret::expose).collect();
        let keys = Some(keys.join(",")).filter(|keys| !keys.is_empty());
        RawMessage::new("JOIN", [names.join(",")].into_iter().chain(keys))
    }

    /// The key of a channel, when it cannot be taken for the keys of several.
    fn key_of(&self, channel: &CaseFolded) -> Option<&Secret> {
        let key = self.channel_keys.get(channel)?;
        let is_one = !key.expose().is_empty() && !key.expose().contains(',');
        is_one.then_some(key)
    }
}
