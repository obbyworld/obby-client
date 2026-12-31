//! What a server lists one line at a time, reported whole: masks, channels, invite links and the
//! message of the day.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::RawMessage;

use super::sending::refusal;
use super::{Client, Event, SendFailure};
use crate::session::time_ms;
use crate::timer::{ANSWER_TIMEOUT_MS, Deadline};

/// The most entries we keep of one list. The rest of a longer one is dropped.
const MAX_LISTED: usize = 50_000;
/// The most lines we keep of the message of the day.
const MAX_MOTD_LINES: usize = 1_000;

/// The numerics of each mask list: its mode, one entry, and the end.
const MASK_LISTS: [(char, &str, &str); 3] = [
    ('b', "367", "368"),
    ('e', "348", "349"),
    ('I', "346", "347"),
];

/// True for a mode whose masks a server lists.
pub(super) fn is_mask_list(mode: char) -> bool {
    MASK_LISTS.iter().any(|(listed, ..)| *listed == mode)
}

/// One entry of a ban, exception or invite list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct ListedMask {
    /// Who it matches, such as `*!*@spam.example`.
    pub mask: String,
    /// Who set it, when the server says.
    pub by: Option<String>,
    /// When, in milliseconds since the Unix epoch.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub set_ms: Option<u64>,
}

/// A channel in the list of the network.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct ListedChannel {
    /// Its name.
    pub name: String,
    /// How many people are in it.
    pub users: u32,
    /// Its topic. Some servers write its modes in front.
    pub topic: Option<String>,
}

/// An invitation link to the network or to one channel.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Invitation {
    /// The identifier used to delete it.
    pub share_id: String,
    /// The channel it joins, or nothing when it invites to the network.
    pub channel: Option<String>,
    /// The link itself.
    pub url: String,
    /// When it was made, in milliseconds since the Unix epoch.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub created_ms: Option<u64>,
    /// How many people have used it.
    pub redeemed: u32,
    /// What it is for.
    pub description: Option<String>,
}

impl Invitation {
    /// `INVITELINK ENTRY <share-id> <channel|*> <created> <redeemed> <url> [:<description>]`.
    fn parse_entry(line: &RawMessage) -> Option<Self> {
        if line.param(0)? != "ENTRY" {
            return None;
        }
        Some(Self {
            share_id: line.param(1)?.to_string(),
            channel: line
                .param(2)
                .filter(|name| *name != "*")
                .map(ToString::to_string),
            created_ms: obby_proto::parse_server_time(line.param(3)?),
            // a count we cannot read is not a reason to drop the whole invitation
            redeemed: line.param(4)?.parse().unwrap_or(0),
            url: line.param(5)?.to_string(),
            description: line.param(6).map(ToString::to_string),
        })
    }
}

/// The lists that have not ended yet.
#[derive(Debug, Default)]
pub(super) struct Listings {
    masks: Vec<ListedMask>,
    channels: Vec<ListedChannel>,
    links: Vec<Invitation>,
    motd: Vec<String>,
}

fn keep<T>(list: &mut Vec<T>, most: usize, entries: impl IntoIterator<Item = T>) {
    let room = most.saturating_sub(list.len());
    list.extend(entries.into_iter().take(room));
}

impl Client {
    /// Take in one line of a list. False when the line is about something else.
    pub(super) fn handle_listing(&mut self, message: &RawMessage) -> bool {
        if self.timers.is_set(&Deadline::ChannelList) {
            if let Some((code, text)) = refused_list(message) {
                self.end_channel_list(SendFailure::Refused { code, text });
                return true;
            }
            if message.is("321") || message.is("322") {
                self.await_channel_list(self.monotonic_ms);
            }
        }
        match message.command.to_ascii_uppercase().as_str() {
            "321" => self.listings.channels.clear(),
            "322" => keep(
                &mut self.listings.channels,
                MAX_LISTED,
                listed_channel(message),
            ),
            "323" => {
                self.timers.clear(&Deadline::ChannelList);
                let channels = core::mem::take(&mut self.listings.channels);
                self.events.push_back(Event::ChannelsListed { channels });
            }
            "375" => self.listings.motd.clear(),
            "372" => keep(
                &mut self.listings.motd,
                MAX_MOTD_LINES,
                message.trailing().map(motd_line),
            ),
            "376" => {
                let text = core::mem::take(&mut self.listings.motd).join("\n");
                self.events
                    .push_back(Event::MessageOfTheDay { text: Some(text) });
            }
            "422" => {
                self.listings.motd.clear();
                self.events.push_back(Event::MessageOfTheDay { text: None });
            }
            "INVITELINK" => keep(
                &mut self.listings.links,
                MAX_LISTED,
                Invitation::parse_entry(message),
            ),
            "NOTE" => return self.handle_invite_note(message),
            command => return self.take_mask(command, message),
        }
        true
    }

    /// Give the server its time for the next line of the list, from this moment on.
    pub(super) fn await_channel_list(&mut self, from_ms: u64) {
        let due_ms = from_ms.saturating_add(ANSWER_TIMEOUT_MS);
        self.timers.set(Deadline::ChannelList, due_ms);
    }

    pub(super) fn end_channel_list(&mut self, reason: SendFailure) {
        self.timers.clear(&Deadline::ChannelList);
        self.listings.channels.clear();
        self.events.push_back(Event::ChannelListFailed { reason });
    }

    fn take_mask(&mut self, command: &str, message: &RawMessage) -> bool {
        for (mode, entry, end) in MASK_LISTS {
            if command == entry {
                keep(&mut self.listings.masks, MAX_LISTED, listed_mask(message));
                return true;
            }
            if command == end {
                self.events.push_back(Event::MasksListed {
                    channel: message.param(1).unwrap_or_default().to_string(),
                    mode,
                    masks: core::mem::take(&mut self.listings.masks),
                });
                return true;
            }
        }
        false
    }

    /// `NOTE INVITELINK LIST_END`, or a change after which we ask for the list again.
    fn handle_invite_note(&mut self, message: &RawMessage) -> bool {
        if message.param(0) != Some("INVITELINK") {
            return false;
        }
        match message.param(1) {
            Some("LIST_END") => {
                let links = core::mem::take(&mut self.listings.links);
                self.events.push_back(Event::InviteLinks { links });
            }
            Some("CREATED" | "DELETED") => {
                self.ask_for_ourselves(RawMessage::new("INVITELINK", ["LIST"]));
            }
            _ => return false,
        }
        true
    }

    /// `INVITE <nick> <channel>` from somebody, or `341 <client> <nick> <channel>` for our own.
    pub(super) fn handle_invite(&mut self, message: &RawMessage) -> bool {
        let is_ours = message.is("341");
        if !is_ours && !message.is("INVITE") {
            return false;
        }
        let first = usize::from(is_ours);
        let inviter = message.source.as_ref().filter(|_| !is_ours);
        let by = inviter
            .map_or(self.nick(), |source| &source.name)
            .to_string();
        let (Some(nick), Some(channel)) = (message.param(first), message.param(first + 1)) else {
            return false;
        };
        // the server confirms our own with 341, and may repeat it to us as one of the operators
        if is_ours || !self.isupport.casemapping().eq(&by, self.nick()) {
            self.events.push_back(Event::Invited {
                channel: channel.to_string(),
                nick: nick.to_string(),
                by,
                username: inviter.and_then(|source| source.user.clone()),
                host: inviter.and_then(|source| source.host.clone()),
            });
        }
        true
    }
}

/// The code and the text of a server that does not answer our `LIST`.
fn refused_list(line: &RawMessage) -> Option<(String, String)> {
    let named = line.param(usize::from(!line.is("FAIL")));
    refusal(line).filter(|_| named == Some("LIST"))
}

/// A line without the `- ` that servers write in front of each.
fn motd_line(text: &str) -> String {
    let text = if text == "-" { "" } else { text };
    text.strip_prefix("- ").unwrap_or(text).to_string()
}

/// `322 <client> <channel> <users> :<topic>`.
fn listed_channel(line: &RawMessage) -> Option<ListedChannel> {
    Some(ListedChannel {
        name: line.param(1)?.to_string(),
        users: line.param(2)?.parse().unwrap_or(0),
        topic: line
            .param(3)
            .filter(|topic| !topic.is_empty())
            .map(ToString::to_string),
    })
}

/// `367 <client> <channel> <mask> [<who> <when>]`.
fn listed_mask(line: &RawMessage) -> Option<ListedMask> {
    let by = line.param(3).and_then(|who| who.split('!').next());
    Some(ListedMask {
        mask: line.param(2)?.to_string(),
        by: by.map(ToString::to_string),
        set_ms: time_ms(line, 4),
    })
}
