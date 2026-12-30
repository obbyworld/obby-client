//! The one call a connection can be in: who may signal it, how it ends, and whose turn it is to
//! offer.
//!
//! # The call
//!
//! ```text
//! no call --Join--> joining --joined--> in call --+
//!    ^                 |                          |
//!    +---- CallEnded --+--------------------------+
//! ```
//!
//! A host starts a call by sending `Join` and gets either `Voice(Joined)` or `CallEnded`. Every
//! call that ends says so once, and nothing here ever joins one by itself.
//! A `Join` right after a `Leave` in the same channel waits until the media server has taken us out
//! of the first call.
//!
//! # Offers and answers
//!
//! The media server never takes an offer of its own back, so when both sides offer at once ours
//! gives way.
//!
//! ```text
//! state      | server offers          | answer arrives | host sends offer | host sends answer
//! -----------+------------------------+----------------+------------------+------------------
//! Idle       | answering              | ignored        | sent, offered    | ignored
//! Making     | answering, offer again | ignored        | sent, offered    | ignored
//! Offered    | answering, offer again | idle           | offer again      | ignored
//! Answering  | answering              | ignored        | offer again      | sent, idle
//! ```
//!
//! "Offer again" means we ask for a fresh offer with [`Event::CallOfferNeeded`] as soon as the
//! state is back to idle, which moves it to making. Joining asks for the first one.
//!
//! `Client::send_voice_signal` documents what this leaves to the host.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::{CaseFolded, Isupport, Message};

use crate::client::Event;
use crate::model::Model;
use crate::room::Room;
use crate::sdp::{Joiner, split};
use crate::turn::usable_urls;
use crate::voice::{Frame, PresenceState, Signal, TurnCredentials};

const JOIN_WAIT_MS: u64 = 30_000;

const LEAVE_WAIT_MS: u64 = 2_000;

/// For each part of an offer, because a server that throttles us can hold every one back a while.
const ANSWER_WAIT_MS: u64 = 120_000;

const MAX_CANDIDATES_HELD: usize = 64;

/// Why a call ended, or never started.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum CallEnd {
    /// We left it, or started another one.
    Left,
    /// We left the channel.
    Parted,
    /// Someone removed us from the channel.
    Kicked {
        /// Who did.
        by: Option<String>,
        /// What they gave as the reason.
        reason: Option<String>,
    },
    /// We left the network.
    Quit,
    /// An operator disconnected us.
    Killed {
        /// Who did.
        by: Option<String>,
        /// What they gave as the reason.
        reason: Option<String>,
    },
    /// The connection to the server dropped.
    Disconnected,
    /// The channel got another name, and the media server knows the call by the old one.
    ChannelRenamed {
        /// The new name, to join the call again under.
        to: String,
    },
    /// Our nick changed, and the media server knows us by the old one.
    NickChanged,
    /// The server turned our request to join down.
    Refused {
        /// What the server said.
        error: Option<String>,
    },
    /// The media server took us out of the call.
    Removed,
    /// The media server did not answer in time.
    Unanswered,
    /// We are not in the channel.
    NotInChannel,
    /// The server has no calls, or the channel is not one that holds them.
    Unsupported,
    /// Another session of ours joined the same call.
    TakenOver,
}

/// What a call needs to know about the connection it runs over.
pub(crate) struct Surroundings<'a> {
    pub(crate) isupport: &'a Isupport,
    pub(crate) model: &'a Model,
    /// The wall clock.
    pub(crate) unix_ms: u64,
    pub(crate) registered: bool,
    /// True when the server acknowledged the capability that calls need.
    pub(crate) has_calls: bool,
    pub(crate) server_is_local: bool,
}

impl Surroundings<'_> {
    fn is_me(&self, nick: &str) -> bool {
        self.isupport.casemapping().eq(nick, &self.model.me.nick)
    }
}

/// What the client does on behalf of a call.
#[derive(Debug)]
pub(crate) enum Effect {
    Send { channel: String, json: String },
    Tell(Event),
}

/// Whose turn it is. The module documentation has the whole table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exchange {
    Idle,
    /// We asked the host for an offer.
    Making,
    /// Ours is on its way.
    Offered,
    /// The host owes this many answers.
    Answering(u8),
}

/// How long the server has left to answer us.
#[derive(Debug, Clone, Copy)]
struct Wait {
    for_ms: u64,
    /// Set by the first tick, because our clock is only as fresh as the host's last one.
    until: Option<u64>,
}

impl Wait {
    fn new(for_ms: u64) -> Self {
        Self {
            for_ms,
            until: None,
        }
    }
}

#[derive(Debug)]
struct Call {
    key: CaseFolded,
    room: Room,
    /// True while we wait for the media server to finish our last call in this channel.
    ///
    /// It closes the old connection a moment after a `leave`, and that removes whoever has our nick
    /// in the call by then.
    join_held: bool,
    exchange: Exchange,
    /// True when the host has more to offer once this exchange is over.
    offer_again: bool,
    /// True when an offer of ours met one of theirs, which the server still has to refuse.
    superseded: bool,
    wait: Option<Wait>,
    parts: Joiner,
    /// Candidates that came before the description they belong to, `None` once it is known.
    held_in: Option<Vec<Signal>>,
    held_out: Option<Vec<Signal>>,
}

impl Call {
    fn new(key: CaseFolded, channel: &str) -> Self {
        Self {
            key,
            room: Room::new(channel),
            join_held: false,
            exchange: Exchange::Idle,
            offer_again: false,
            superseded: false,
            wait: None,
            parts: Joiner::default(),
            held_in: Some(Vec::new()),
            held_out: Some(Vec::new()),
        }
    }

    fn tell(&self, signal: Signal, out: &mut Vec<Effect>) {
        out.push(Effect::Tell(Event::Voice {
            channel: self.room.channel.clone(),
            signal,
        }));
    }

    fn transmit(&self, json: String, out: &mut Vec<Effect>) {
        out.push(Effect::Send {
            channel: self.room.channel.clone(),
            json,
        });
    }

    fn ask_to_join(&mut self, out: &mut Vec<Effect>) {
        self.join_held = false;
        self.wait = Some(Wait::new(JOIN_WAIT_MS));
        let join = Signal::Join {
            channel: self.room.channel.clone(),
        };
        self.transmit(join.to_json(), out);
    }

    /// Finish an exchange, and start the next one when it is already wanted.
    fn settle(&mut self, out: &mut Vec<Effect>) {
        self.wait = None;
        self.exchange = Exchange::Idle;
        if core::mem::take(&mut self.offer_again) {
            self.want_offer(out);
        }
    }

    fn want_offer(&mut self, out: &mut Vec<Effect>) {
        if self.exchange != Exchange::Idle {
            self.offer_again = true;
            return;
        }
        self.exchange = Exchange::Making;
        out.push(Effect::Tell(Event::CallOfferNeeded {
            channel: self.room.channel.clone(),
        }));
    }

    // --------------------------------------------------------------------- from the server

    /// Take in one whole signal, saying why the call is over when that is what it means.
    fn hear(
        &mut self,
        signal: Signal,
        around: &Surroundings<'_>,
        out: &mut Vec<Effect>,
    ) -> Option<CallEnd> {
        match signal {
            Signal::Joined { .. } if self.room.joined => return Some(CallEnd::TakenOver),
            Signal::Joined { .. } => self.admit(signal, around, out),
            Signal::Error { error } if !self.room.joined => {
                return Some(CallEnd::Refused { error });
            }
            _ if !self.room.joined => {}
            Signal::Error { error } => return self.hear_error(error, out),
            Signal::Offer { .. } => self.hear_offer(signal, around, out),
            Signal::Answer { .. } if self.exchange == Exchange::Offered => {
                self.superseded = false;
                self.take_in(signal, around, out);
                self.release_candidates_in(out);
                self.settle(out);
            }
            Signal::Ice { .. } => match &mut self.held_in {
                Some(held) if held.len() < MAX_CANDIDATES_HELD => held.push(signal),
                Some(_) => {}
                None => self.tell(signal, out),
            },
            Signal::Presence {
                ref member,
                state: PresenceState::Left,
                ..
            } if around.is_me(member) => return Some(CallEnd::Removed),
            Signal::Presence { .. } | Signal::Role { .. } | Signal::React { .. } => {
                self.take_in(signal, around, out);
            }
            _ => {}
        }
        None
    }

    fn take_in(&mut self, signal: Signal, around: &Surroundings<'_>, out: &mut Vec<Effect>) {
        self.room.apply(
            &around.model.me.nick,
            &signal,
            around.isupport.casemapping(),
        );
        self.tell(signal, out);
    }

    fn admit(&mut self, mut signal: Signal, around: &Surroundings<'_>, out: &mut Vec<Effect>) {
        if let Signal::Joined { turn, .. } = &mut signal {
            *turn = turn.take().and_then(|turn| {
                let urls = usable_urls(&turn.urls, around.server_is_local);
                (!urls.is_empty()).then_some(TurnCredentials { urls, ..turn })
            });
        }
        self.take_in(signal, around, out);
        self.settle(out);
        self.want_offer(out);
    }

    fn hear_offer(&mut self, signal: Signal, around: &Surroundings<'_>, out: &mut Vec<Effect>) {
        let owed = match self.exchange {
            Exchange::Answering(owed) => owed,
            Exchange::Idle => 0,
            Exchange::Making => {
                self.offer_again = true;
                0
            }
            Exchange::Offered => {
                self.superseded = true;
                self.offer_again = true;
                0
            }
        };
        self.exchange = Exchange::Answering(owed.saturating_add(1));
        self.wait = None;
        self.take_in(signal, around, out);
        self.release_candidates_in(out);
    }

    fn release_candidates_in(&mut self, out: &mut Vec<Effect>) {
        for candidate in self.held_in.take().unwrap_or_default() {
            self.tell(candidate, out);
        }
    }

    fn hear_error(&mut self, error: Option<String>, out: &mut Vec<Effect>) -> Option<CallEnd> {
        let text = error.as_deref().unwrap_or_default();
        if text == "not_in_room" {
            return Some(CallEnd::Removed);
        }
        let about_our_offer = ["set_remote:", "create_answer:", "set_local:"]
            .iter()
            .any(|step| text.starts_with(step));
        if about_our_offer && core::mem::take(&mut self.superseded) {
            return None;
        }
        self.tell(Signal::Error { error }, out);
        if about_our_offer && self.exchange == Exchange::Offered {
            self.settle(out);
        }
        None
    }

    // --------------------------------------------------------------------- from the host

    fn say(&mut self, signal: Signal, split_id: &str, out: &mut Vec<Effect>) {
        match (&signal, self.exchange) {
            (Signal::Offer { .. }, Exchange::Idle | Exchange::Making) => {
                self.exchange = Exchange::Offered;
                self.say_description(&signal, split_id, out);
            }
            (Signal::Offer { .. }, _) => self.offer_again = true,
            (Signal::Answer { .. }, Exchange::Answering(owed)) => {
                self.say_description(&signal, split_id, out);
                if owed > 1 {
                    self.exchange = Exchange::Answering(owed - 1);
                } else {
                    self.settle(out);
                }
            }
            (Signal::Ice { .. }, _) => match &mut self.held_out {
                Some(held) if held.len() < MAX_CANDIDATES_HELD => held.push(signal),
                Some(_) => {}
                None => self.transmit(signal.to_json(), out),
            },
            (
                Signal::Mic { .. }
                | Signal::Video { .. }
                | Signal::Screen { .. }
                | Signal::Hand { .. }
                | Signal::Deaf { .. }
                | Signal::Speaking
                | Signal::Silent
                | Signal::React { .. }
                | Signal::Promote { .. }
                | Signal::Demote { .. },
                _,
            ) => self.transmit(signal.to_json(), out),
            // the rest are the server's to send
            _ => {}
        }
    }

    fn say_description(&mut self, signal: &Signal, split_id: &str, out: &mut Vec<Effect>) {
        let sdp = signal.sdp().unwrap_or_default();
        let Some(frames) = split(signal, sdp, split_id) else {
            let error = Some("sdp_too_large".to_string());
            self.tell(Signal::Error { error }, out);
            if self.exchange == Exchange::Offered {
                self.settle(out);
            }
            return;
        };
        if self.exchange == Exchange::Offered {
            let parts = u64::try_from(frames.len()).unwrap_or(1);
            self.wait = Some(Wait::new(ANSWER_WAIT_MS.saturating_mul(parts)));
        }
        for json in frames {
            self.transmit(json, out);
        }
        for candidate in self.held_out.take().unwrap_or_default() {
            self.transmit(candidate.to_json(), out);
        }
    }
}

/// The call this connection is in, if it is in one.
#[derive(Debug, Default)]
pub(crate) struct Calls {
    /// The name our own server signs with, learnt from its welcome.
    server: Option<String>,
    call: Option<Call>,
    /// The channel whose call we left and the media server has not taken us out of yet.
    leaving: Option<CaseFolded>,
    /// The channel of a call that ended while the media server may still have us in it.
    left_behind: Option<CaseFolded>,
    /// Counts the descriptions we sent, because the parts of each need an id of their own.
    descriptions: u64,
    effects: Vec<Effect>,
}

impl Calls {
    pub(crate) fn room(&self) -> Option<&Room> {
        self.call.as_ref().map(|call| &call.room)
    }

    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        core::mem::take(&mut self.effects)
    }

    /// A new session began, which no call survives.
    pub(crate) fn welcomed(&mut self, message: &Message) {
        self.end(CallEnd::Disconnected);
        self.leaving = None;
        self.server = message.source.as_ref().map(|source| source.name.clone());
    }

    /// Take in a frame off the wire. Anything but our own server speaking about our own call is
    /// dropped here.
    pub(crate) fn hear(&mut self, message: &Message, frame: Frame, around: &Surroundings<'_>) {
        if !self.is_from_our_server(message) {
            return;
        }
        let target = message.param(0).unwrap_or_default();
        if self.leaving.is_some()
            && self.leaving == Some(around.isupport.fold(target))
            && matches!(&frame.signal, Signal::Presence { member, state: PresenceState::Left, .. }
                if around.is_me(member))
        {
            self.let_go();
            return;
        }
        let Some(call) = self.call.as_mut().filter(|call| !call.join_held) else {
            return;
        };
        let to_us = around.is_me(target);
        let is_ours = |channel: &str| around.isupport.fold(channel) == call.key;
        let is_broadcast = matches!(
            frame.signal,
            Signal::Presence { .. } | Signal::Role { .. } | Signal::React { .. }
        );
        if !(to_us || is_broadcast && is_ours(target))
            || !frame.channel.as_deref().is_none_or(is_ours)
            || around.model.channel(&call.key).is_none()
        {
            return;
        }
        let signal = match frame.chunk {
            Some(chunk) if call.room.joined => call.parts.push(&chunk, frame.signal),
            Some(_) => None,
            None => Some(frame.signal),
        };
        if let Some(reason) = signal.and_then(|signal| call.hear(signal, around, &mut self.effects))
        {
            self.end(reason);
        }
    }

    /// A replayed frame carries the batch it came in, and only a live one says how things are now.
    fn is_from_our_server(&self, message: &Message) -> bool {
        let is_server = message.source.as_ref().is_none_or(|source| {
            source.user.is_none()
                && source.host.is_none()
                && self
                    .server
                    .as_ref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&source.name))
        });
        is_server && message.tag("batch").is_none()
    }

    pub(crate) fn say(&mut self, channel: &str, signal: Signal, around: &Surroundings<'_>) {
        if matches!(signal, Signal::Join { .. }) {
            self.start(channel, around);
            return;
        }
        let key = around.isupport.fold(channel);
        let Some(call) = self.call.as_mut().filter(|call| call.key == key) else {
            return;
        };
        if matches!(signal, Signal::Leave { .. }) {
            self.leave(CallEnd::Left);
        } else if call.room.joined {
            self.descriptions = self.descriptions.wrapping_add(1);
            let split_id = alloc::format!("{:x}-{:x}", around.unix_ms, self.descriptions);
            call.say(signal, &split_id, &mut self.effects);
        }
    }

    pub(crate) fn request_offer(&mut self, channel: &CaseFolded) {
        if let Some(call) = &mut self.call
            && call.key == *channel
            && call.room.joined
        {
            call.want_offer(&mut self.effects);
        }
    }

    fn start(&mut self, channel: &str, around: &Surroundings<'_>) {
        let key = around.isupport.fold(channel);
        if let Some(call) = &self.call
            && call.key == key
            && !call.room.joined
        {
            return;
        }
        let held = around.model.channel(&key);
        let refusal = if !around.registered {
            Some(CallEnd::Disconnected)
        } else if !around.has_calls || !channel.starts_with(['^', '$']) {
            Some(CallEnd::Unsupported)
        } else if held.is_none() {
            Some(CallEnd::NotInChannel)
        } else {
            None
        };
        if let Some(reason) = refusal {
            if self.call.as_ref().is_some_and(|call| call.key == key) {
                self.leave(reason);
                return;
            }
            self.effects.push(Effect::Tell(Event::CallEnded {
                channel: channel.to_string(),
                reason,
            }));
            return;
        }
        self.leave(CallEnd::Left);
        // the media server files the call under the name we write in the frame, and everything after
        // that under the name the IRC server uses, so both have to be the same spelling
        let channel = held.map_or(channel, |held| held.name.as_str());
        let mut call = Call::new(key, channel);
        if self.left_behind.take_if(|left| *left == call.key).is_some() {
            self.say_leave(&call.key, channel);
        }
        if self.leaving.as_ref() == Some(&call.key) {
            call.join_held = true;
            call.wait = Some(Wait::new(LEAVE_WAIT_MS));
        } else {
            call.ask_to_join(&mut self.effects);
        }
        self.call = Some(call);
    }

    /// The media server took us out of the call we left, so a new one there can start.
    fn let_go(&mut self) {
        self.leaving = None;
        if let Some(call) = self.call.as_mut().filter(|call| call.join_held) {
            call.ask_to_join(&mut self.effects);
        }
    }

    /// End the call and tell the media server.
    fn leave(&mut self, reason: CallEnd) {
        if let Some(call) = self.call.as_ref().filter(|call| !call.join_held) {
            let (key, channel) = (call.key.clone(), call.room.channel.clone());
            self.say_leave(&key, &channel);
        }
        self.end(reason);
    }

    fn say_leave(&mut self, key: &CaseFolded, channel: &str) {
        self.leaving = Some(key.clone());
        let channel = channel.to_string();
        let leave = Signal::Leave {
            channel: channel.clone(),
        };
        self.effects.push(Effect::Send {
            channel,
            json: leave.to_json(),
        });
    }

    /// End the call, for when the media server knows already or can no longer be told.
    pub(crate) fn end(&mut self, reason: CallEnd) {
        if let Some(call) = self.call.take() {
            if matches!(
                reason,
                CallEnd::Kicked { .. } | CallEnd::Disconnected | CallEnd::TakenOver
            ) {
                self.left_behind = Some(call.key);
            }
            self.effects.push(Effect::Tell(Event::CallEnded {
                channel: call.room.channel,
                reason,
            }));
        }
    }

    /// End the call when a line says we are no longer where it is.
    pub(crate) fn watch(&mut self, message: &Message, around: &Surroundings<'_>) {
        if let Some(call) = &self.call
            && let Some(reason) = call.ended_by(message, around)
        {
            self.end(reason);
        }
    }

    pub(crate) fn tick(&mut self, now_ms: u64) {
        let Some(call) = &mut self.call else {
            return;
        };
        let Some(wait) = &mut call.wait else {
            return;
        };
        let until = *wait.until.get_or_insert(now_ms.saturating_add(wait.for_ms));
        if now_ms < until {
            return;
        }
        if call.join_held {
            self.let_go();
        } else {
            self.leave(CallEnd::Unanswered);
        }
    }

    /// When the next tick has something to do for the call.
    pub(crate) fn due(&self, now_ms: u64) -> Option<u64> {
        let wait = self.call.as_ref()?.wait?;
        Some(wait.until.unwrap_or(now_ms))
    }
}

impl Call {
    fn ended_by(&self, message: &Message, around: &Surroundings<'_>) -> Option<CallEnd> {
        let by = message.source.as_ref().map(|source| source.name.clone());
        let is_ours = |channel: &str| around.isupport.fold(channel) == self.key;
        let is_me = |nick: &str| around.is_me(nick);
        let first = message.param(0).unwrap_or_default();
        let second = message.param(1).unwrap_or_default();
        let by_me = by.as_deref().is_some_and(is_me);
        let reason = |index: usize| message.param(index).map(str::to_string);
        match message.command.to_ascii_uppercase().as_str() {
            "PART" if by_me && first.split(',').any(is_ours) => Some(CallEnd::Parted),
            "KICK" if is_ours(first) && is_me(second) => Some(CallEnd::Kicked {
                by,
                reason: reason(2),
            }),
            "QUIT" if by_me => Some(CallEnd::Quit),
            "KILL" if is_me(first) => Some(CallEnd::Killed {
                by,
                reason: reason(1),
            }),
            "RENAME" if is_ours(first) => Some(CallEnd::ChannelRenamed {
                to: second.to_string(),
            }),
            "NICK" if by_me && first != around.model.me.nick => Some(CallEnd::NickChanged),
            "401" | "403" | "404" | "442" if !self.room.joined && is_ours(second) => {
                Some(CallEnd::Refused {
                    error: message.trailing().map(str::to_string),
                })
            }
            _ => None,
        }
    }
}
