//! Who is in the call, and what each of them is doing.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::{CaseFolded, Casemapping};

use crate::voice::{
    OnOff, PresenceState, Role, RoomKind, Signal, ToggleKind, TrackHint, TurnCredentials,
};

const MAX_PARTICIPANTS: usize = 1_000;

/// One participant's state within a [`Room`].
///
/// A toggle is `None` for someone who was in the call before us, until they use it: the media
/// server announces each change and never says how things stood when we joined.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceParticipant"))]
pub struct Participant {
    /// Their nick as the server spells it, since the map that holds them is keyed by a fold that
    /// throws that spelling away.
    pub nick: String,
    /// Whether they may publish. A viewer in a `$` channel only listens.
    pub role: Role,
    /// Microphone on.
    pub mic: Option<OnOff>,
    /// Camera on.
    pub video: Option<OnOff>,
    /// Screen share active.
    pub screen: Option<OnOff>,
    /// Hand raised.
    pub hand: Option<OnOff>,
    /// Not receiving room audio.
    pub deaf: Option<OnOff>,
    /// Talking now, as their own voice detector last reported it.
    pub speaking: OnOff,
}

impl Participant {
    fn new(nick: &str, role: Role, toggles: Option<OnOff>) -> Self {
        Self {
            nick: nick.to_string(),
            role,
            mic: toggles,
            video: toggles,
            screen: toggles,
            hand: toggles,
            deaf: toggles,
            speaking: OnOff::Off,
        }
    }

    fn set(&mut self, toggle: ToggleKind, state: OnOff) {
        let field = match toggle {
            ToggleKind::Mic => &mut self.mic,
            ToggleKind::Video => &mut self.video,
            ToggleKind::Screen => &mut self.screen,
            ToggleKind::Hand => &mut self.hand,
            ToggleKind::Deaf => &mut self.deaf,
        };
        *field = Some(state);
    }

    fn apply(&mut self, state: PresenceState, kind: Option<ToggleKind>) {
        match (state, kind) {
            (PresenceState::On, Some(kind)) => self.set(kind, OnOff::On),
            (PresenceState::Off, Some(kind)) => self.set(kind, OnOff::Off),
            (PresenceState::DeafOn, _) => self.set(ToggleKind::Deaf, OnOff::On),
            (PresenceState::DeafOff, _) => self.set(ToggleKind::Deaf, OnOff::Off),
            (PresenceState::Speaking, _) => self.speaking = OnOff::On,
            (PresenceState::Silent, _) => self.speaking = OnOff::Off,
            _ => {}
        }
    }
}

/// The call we are in: its channel, everyone in it, and what the media server gave us for it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceRoom"))]
pub struct Room {
    /// The channel the call is in, as the server spells it.
    pub channel: String,
    /// Whether every member publishes, or only the streamer and whoever they promote.
    pub kind: RoomKind,
    /// False while we wait for the media server to let us in.
    pub joined: bool,
    /// Everyone in the call and ourselves, keyed by their folded nick.
    pub participants: BTreeMap<CaseFolded, Participant>,
    /// Whose media each incoming track is, as the last offer or answer named them.
    pub tracks: Vec<TrackHint>,
    /// The TURN credentials for this call, when the server sent any we may use.
    pub turn: Option<TurnCredentials>,
}

impl Room {
    /// A call we have asked to join, whose kind follows the `^`/`$` prefix.
    pub(crate) fn new(channel: &str) -> Self {
        Self {
            channel: channel.to_string(),
            kind: RoomKind::for_channel(channel),
            joined: false,
            participants: BTreeMap::new(),
            tracks: Vec::new(),
            turn: None,
        }
    }

    /// Apply one signal from the server. `me` is our own nick.
    pub(crate) fn apply(&mut self, me: &str, signal: &Signal, casemap: Casemapping) {
        match signal {
            Signal::Joined {
                members,
                mode,
                role,
                streamers,
                turn,
                tracks,
            } => {
                self.joined = true;
                self.kind = mode.unwrap_or(self.kind);
                self.turn.clone_from(turn);
                self.tracks = tracks.clone().unwrap_or_default();
                self.participants.clear();
                let streamers = streamers.as_deref().unwrap_or_default();
                let role_of = |nick: &str| self.role_in(nick, streamers, casemap);
                let mut present: Vec<Participant> = members
                    .iter()
                    .map(|nick| Participant::new(nick, role_of(nick), None))
                    .collect();
                let mine = role.unwrap_or_else(|| role_of(me));
                present.insert(0, Participant::new(me, mine, Some(OnOff::Off)));
                for person in present {
                    self.person(&person.nick, casemap, || person.clone());
                }
            }
            Signal::Presence {
                member,
                state: PresenceState::Left,
                ..
            } => {
                self.participants.remove(&casemap.fold(member));
            }
            Signal::Presence {
                member,
                state: PresenceState::Joined,
                role,
                ..
            } => {
                let role = role.unwrap_or_else(|| self.role_in(member, &[], casemap));
                self.participants.remove(&casemap.fold(member));
                self.person(member, casemap, || {
                    Participant::new(member, role, Some(OnOff::Off))
                });
            }
            Signal::Presence {
                member,
                state,
                kind,
                ..
            } => {
                if let Some(person) = self.known(member, casemap) {
                    person.apply(*state, *kind);
                }
            }
            Signal::Role { member, role } => {
                if let Some(person) = self.known(member, casemap) {
                    person.role = *role;
                }
            }
            Signal::Offer { tracks, .. } | Signal::Answer { tracks, .. } => {
                self.tracks = tracks.clone().unwrap_or_default();
            }
            _ => {}
        }
    }

    /// Someone the server just named, added when we had not heard of them.
    fn known(&mut self, nick: &str, casemap: Casemapping) -> Option<&mut Participant> {
        let role = self.role_in(nick, &[], casemap);
        self.person(nick, casemap, || Participant::new(nick, role, None))
    }

    fn person(
        &mut self,
        nick: &str,
        casemap: Casemapping,
        new: impl FnOnce() -> Participant,
    ) -> Option<&mut Participant> {
        let key = casemap.fold(nick);
        if self.participants.len() >= MAX_PARTICIPANTS && !self.participants.contains_key(&key) {
            return None;
        }
        Some(self.participants.entry(key).or_insert_with(new))
    }

    fn role_in(&self, nick: &str, streamers: &[String], casemap: Casemapping) -> Role {
        let publishes = self.kind == RoomKind::Publish
            || streamers.iter().any(|streamer| casemap.eq(streamer, nick));
        if publishes {
            Role::Publisher
        } else {
            Role::Viewer
        }
    }
}
