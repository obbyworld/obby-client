//! Voice signalling: the `obsidianirc/rtc` frame types and their JSON.
//!
//! `RTCPeerConnection`, codecs and `getUserMedia` never appear here; an `sdp` value is an opaque
//! string we never parse. `call.rs` decides what a frame means for the call we are in.
//!
//! The published <https://github.com/obbyworld/extensions/blob/main/voice.md> documents 9 of the
//! 19 frame types actually on the
//! wire, so [`Signal`] follows the wire. [`Signal::to_json`] and [`Signal::from_json`] implement that
//! wire's JSON directly, by hand: this crate has no JSON library in its dependency graph to lean
//! on, and the exact shape (three incompatible `presence` bodies under one `type`, chunk fields
//! flattened onto `offer`/`answer` rather than nested, a redundant `state` on `speaking`/
//! `silent`) is precise enough that a generic derive could not produce it without the same
//! amount of per-field annotation this hand-written codec already is. The
//! `#[cfg_attr(feature = "serde", derive(...))]` on every public type here is the same generic,
//! non-wire convenience every other module in this crate offers; it does not attempt to match
//! the wire shape.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::json::{Json, field_string};

/// The tag a frame rides on. It is a server tag, so only the server can attach one: we send ours on
/// a TAGMSG to the room, and every frame we read was vetted by the server.
pub(crate) const RTC_TAG: &str = "obsidianirc/rtc";

// ---------------------------------------------------------------------------------------------
// Writing the JSON shapes this module puts on the wire. Reading them is `crate::json`.
// ---------------------------------------------------------------------------------------------

impl Json {
    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => {
                let _ = write!(out, "{n}");
            }
            Json::Str(s) => write_json_string(s, out),
            Json::Array(items) => write_json_array(items, out),
            Json::Object(fields) => write_json_object(fields, out),
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            Json::Num(n) => u32::try_from(*n).ok(),
            _ => None,
        }
    }
}

fn write_json_array(items: &[Json], out: &mut String) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        item.write(out);
    }
    out.push(']');
}

fn write_json_object(fields: &[(String, Json)], out: &mut String) {
    out.push('{');
    for (i, (key, value)) in fields.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_json_string(key, out);
        out.push(':');
        value.write(out);
    }
    out.push('}');
}

pub(crate) fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (u32::from(c)) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn obj(pairs: Vec<(&str, Json)>) -> Json {
    Json::Object(
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
    )
}

fn opt_field(fields: &mut Vec<(String, Json)>, key: &str, value: Option<Json>) {
    if let Some(value) = value {
        fields.push((key.to_string(), value));
    }
}

fn strings_json(items: &[String]) -> Json {
    Json::Array(items.iter().map(|s| Json::Str(s.clone())).collect())
}

/// Every string in an array, skipping anything else in it.
fn strings(value: &Json) -> Option<Vec<String>> {
    let items = value.as_array()?;
    Some(
        items
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_string)
            .collect(),
    )
}

fn field_string_opt(value: &Json, key: &str) -> Option<String> {
    value.field(key).and_then(Json::as_str).map(str::to_string)
}

fn field_u32(value: &Json, key: &str) -> Option<u32> {
    value.field(key)?.as_u32()
}

// ---------------------------------------------------------------------------------------------
// Small enumerated wire values shared by several frame types.
// ---------------------------------------------------------------------------------------------

/// The two states an intent frame like `mic` or `hand` toggles between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum OnOff {
    /// The feature is enabled.
    On,
    /// The feature is disabled.
    Off,
}

impl OnOff {
    fn wire(self) -> &'static str {
        match self {
            OnOff::On => "on",
            OnOff::Off => "off",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "on" => Some(OnOff::On),
            "off" => Some(OnOff::Off),
            _ => None,
        }
    }
}

/// Whether a room participant may publish audio and video, or only receive it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceRole"))]
pub enum Role {
    /// May publish: everyone in a `^` room, and the streamer plus their promotions in a `$` room.
    Publisher,
    /// Receives only: never true in a `^` room; anyone not promoted in a `$` room.
    Viewer,
}

impl Role {
    fn wire(self) -> &'static str {
        match self {
            Role::Publisher => "streamer",
            Role::Viewer => "viewer",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "streamer" => Some(Role::Publisher),
            "viewer" => Some(Role::Viewer),
            _ => None,
        }
    }
}

/// Who may publish in a voice room, decided by the channel's sigil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceRoomKind"))]
pub enum RoomKind {
    /// A `^` channel: every member publishes their own microphone for free.
    Publish,
    /// A `$` channel: a streamer and whoever they promote publish; everyone else watches.
    Stream,
}

impl RoomKind {
    fn wire(self) -> &'static str {
        match self {
            RoomKind::Publish => "voice",
            RoomKind::Stream => "stream",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "voice" => Some(RoomKind::Publish),
            "stream" => Some(RoomKind::Stream),
            _ => None,
        }
    }

    /// The kind a channel's own name implies: `$` streams, everything else publishes.
    pub(crate) fn for_channel(channel: &str) -> Self {
        if channel.starts_with('$') {
            RoomKind::Stream
        } else {
            RoomKind::Publish
        }
    }
}

/// Which per-participant toggle a `presence` notification reports, for its toggle sub-shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceToggle"))]
pub enum ToggleKind {
    /// Microphone.
    Mic,
    /// Camera.
    Video,
    /// Screen share.
    Screen,
    /// Raised hand.
    Hand,
    /// Not receiving room audio.
    Deaf,
}

impl ToggleKind {
    fn wire(self) -> &'static str {
        match self {
            ToggleKind::Mic => "mic",
            ToggleKind::Video => "video",
            ToggleKind::Screen => "screen",
            ToggleKind::Hand => "hand",
            ToggleKind::Deaf => "deaf",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "mic" => Some(ToggleKind::Mic),
            "video" => Some(ToggleKind::Video),
            "screen" => Some(ToggleKind::Screen),
            "hand" => Some(ToggleKind::Hand),
            "deaf" => Some(ToggleKind::Deaf),
            _ => None,
        }
    }
}

/// The `state` a `presence` notification carries.
///
/// One wire `type: "presence"` actually carries three incompatible shapes: a membership change (`Joined`/`Left`), a toggle
/// (`On`/`Off`, read together with [`Signal::Presence`]'s `kind`), or an activity flag
/// (`Speaking`/`Silent`/`DeafOn`/`DeafOff`, which carries no `kind` at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "VoicePresence"))]
pub enum PresenceState {
    /// `member` joined the room. Carries a `role` only in a `$` room.
    Joined,
    /// `member` left the room.
    Left,
    /// The toggle named by `kind` turned on.
    On,
    /// The toggle named by `kind` turned off.
    Off,
    /// `member` started talking, as detected by their own voice-activity detector.
    Speaking,
    /// `member` stopped talking.
    Silent,
    /// `member` deafened themself.
    DeafOn,
    /// `member` un-deafened themself.
    DeafOff,
    /// A state newer than this engine. `member` is in the call all the same.
    Unknown,
}

impl PresenceState {
    fn wire(self) -> &'static str {
        match self {
            PresenceState::Joined => "joined",
            PresenceState::Left => "left",
            PresenceState::On => "on",
            PresenceState::Off => "off",
            PresenceState::Speaking => "speaking",
            PresenceState::Silent => "silent",
            PresenceState::DeafOn => "deaf-on",
            PresenceState::DeafOff => "deaf-off",
            PresenceState::Unknown => "unknown",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "joined" => PresenceState::Joined,
            "left" => PresenceState::Left,
            "on" => PresenceState::On,
            "off" => PresenceState::Off,
            "speaking" => PresenceState::Speaking,
            "silent" => PresenceState::Silent,
            "deaf-on" => PresenceState::DeafOn,
            "deaf-off" => PresenceState::DeafOff,
            _ => PresenceState::Unknown,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Supporting frame payloads.
// ---------------------------------------------------------------------------------------------

/// Whose media one incoming track is.
///
/// The media server sends the whole list each time it changes, because the `msid` in a session
/// description does not name the member on every platform.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceTrackHint"))]
pub struct TrackHint {
    /// The track's id, as the media stack reports it.
    pub track_id: String,
    /// The member whose media it is.
    pub member: String,
    /// `audio` or `video`. The media server calls a shared screen `video` too.
    pub kind: String,
    /// The media line that carries it, once the media server has given it one.
    pub mid: Option<String>,
}

impl TrackHint {
    fn to_json(&self) -> Json {
        let mut fields = alloc::vec![
            ("track_id".to_string(), Json::Str(self.track_id.clone())),
            ("member".to_string(), Json::Str(self.member.clone())),
            ("kind".to_string(), Json::Str(self.kind.clone())),
        ];
        opt_field(&mut fields, "mid", self.mid.clone().map(Json::Str));
        Json::Object(fields)
    }

    fn from_json(value: &Json) -> Option<Self> {
        Some(Self {
            track_id: field_string(value, "track_id")?,
            member: field_string(value, "member")?,
            kind: field_string(value, "kind")?,
            mid: field_string_opt(value, "mid"),
        })
    }
}

/// TURN/STUN credentials the SFU hands us on `joined`.
///
/// These are short-lived, and nothing in the `joined` handshake or anywhere else in the
/// signalling plane ever refreshes them mid-call. A call that outlives them loses its relay path
/// with no warning;
/// whoever integrates this signalling plane needs to leave and rejoin (or otherwise trigger a
/// fresh `joined`) before that happens, since nothing here does it automatically.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct TurnCredentials {
    /// The `turn:`, `turns:` and `stun:` addresses to try, in order.
    ///
    /// We check only that each is well formed. Whether to connect to one is the host's decision,
    /// because it learns the user's address, and may be on the user's own network.
    pub urls: Vec<String>,
    /// The short-lived TURN username.
    pub username: String,
    /// The short-lived TURN password.
    pub password: String,
}

impl core::fmt::Debug for TurnCredentials {
    /// Hand-written because a derived one would print the password into whatever log a host writes
    /// its events to.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TurnCredentials")
            .field("urls", &self.urls)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl TurnCredentials {
    fn to_json(&self) -> Json {
        obj(alloc::vec![
            ("urls", strings_json(&self.urls)),
            ("username", Json::Str(self.username.clone())),
            ("password", Json::Str(self.password.clone())),
        ])
    }

    fn from_json(value: &Json) -> Option<Self> {
        let urls = match value.field("urls")? {
            Json::Str(one) => alloc::vec![one.clone()],
            many @ Json::Array(_) => strings(many)?,
            _ => return None,
        };
        Some(Self {
            urls,
            username: field_string(value, "username")?,
            password: field_string(value, "password")?,
        })
    }
}

/// The chunk-correlation fields riding alongside a split `sdp` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChunkMeta {
    /// The id every chunk of one split frame shares.
    pub(crate) id: String,
    /// This chunk's 0-based position.
    pub(crate) seq: u32,
    /// How many chunks the split frame was cut into.
    pub(crate) total: u32,
}

/// One frame off the wire, with the parts of the envelope no signal carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) signal: Signal,
    /// The channel the frame says it is about. The ones sent to our nick mostly say nothing.
    pub(crate) channel: Option<String>,
    /// Set when the frame is one part of a larger session description.
    pub(crate) chunk: Option<ChunkMeta>,
}

impl Frame {
    pub(crate) fn from_json(text: &str) -> Option<Self> {
        let value = Json::parse(text)?;
        let chunk = match value.field("id") {
            Some(id) => Some(ChunkMeta {
                id: id.as_str()?.to_string(),
                seq: field_u32(&value, "seq")?,
                total: field_u32(&value, "total")?,
            }),
            None => None,
        };
        Some(Self {
            signal: Signal::from_value(&value)?,
            channel: field_string_opt(&value, "channel"),
            chunk,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Signal: every `obsidianirc/rtc` frame type.
// ---------------------------------------------------------------------------------------------

/// One `obsidianirc/rtc` signalling frame.
///
/// Every variant is one JSON object's `type`. The published
/// <https://github.com/obbyworld/extensions/blob/main/voice.md> documents only 9 of these, the
/// wire carries 19, and this enum follows the wire. Outbound intent and inbound notification are modelled as distinct shapes where the
/// wire actually distinguishes them (`mic`/`video`/`screen`/`hand`/`speaking`/`silent`/`deaf`
/// versus the `presence` they get rebroadcast as; `promote`/`demote` versus `role`), rather than
/// collapsed into one type as the published table's prose implies.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceSignal"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Signal {
    /// Ask to join a voice room. Client to server.
    Join {
        /// The channel to join.
        channel: String,
    },
    /// Leave a voice room. Client to server.
    ///
    /// A reconnect should send this before rejoining: a dropped link otherwise leaves the SFU
    /// holding a dead peer for this nick, which answers a plain `join` with "already joined"
    /// rather than a fresh handshake.
    Leave {
        /// The channel to leave.
        channel: String,
    },
    /// The server admitted us to the room. Server to client.
    Joined {
        /// The nick of everyone who was in the call before us.
        members: Vec<String>,
        /// The room's kind, present only for a `$` channel.
        mode: Option<RoomKind>,
        /// The role granted to us specifically, present only for a `$` channel.
        role: Option<Role>,
        /// Who currently publishes, for a `$` channel.
        streamers: Option<Vec<String>>,
        /// The TURN credentials for this call.
        turn: Option<TurnCredentials>,
        /// Hints mapping media lines to the members they belong to.
        tracks: Option<Vec<TrackHint>>,
    },
    /// An SDP offer, from either side: ours to the SFU, or the SFU renegotiating with us.
    Offer {
        /// The whole offer SDP, whatever its size.
        sdp: String,
        /// Whose media each track is. Only the server sends these.
        tracks: Option<Vec<TrackHint>>,
    },
    /// An SDP answer, from either side.
    Answer {
        /// The whole answer SDP, whatever its size.
        sdp: String,
        /// Whose media each track is. Only the server sends these.
        tracks: Option<Vec<TrackHint>>,
    },
    /// One ICE candidate, from either side.
    Ice {
        /// The candidate string.
        cand: String,
        /// The media line it applies to.
        mid: Option<String>,
        /// The media line's index, when `mid` is absent.
        mlineidx: Option<u32>,
    },
    /// A room or participant state change. Server to client only.
    Presence {
        /// Who this is about.
        member: String,
        /// What changed.
        state: PresenceState,
        /// Which toggle, when `state` is [`PresenceState::On`] or [`PresenceState::Off`].
        kind: Option<ToggleKind>,
        /// The role granted, when `state` is [`PresenceState::Joined`] in a `$` room.
        role: Option<Role>,
    },
    /// Our microphone toggled. Client to server; the server rebroadcasts it as `presence`.
    Mic {
        /// The new state.
        state: OnOff,
    },
    /// Our camera toggled.
    Video {
        /// The new state.
        state: OnOff,
    },
    /// Our screen share toggled.
    Screen {
        /// The new state.
        state: OnOff,
    },
    /// Our raised hand toggled.
    Hand {
        /// The new state.
        state: OnOff,
    },
    /// Our deafen toggled.
    ///
    /// A room learns that someone deafened only from this frame, so we send it the way we send
    /// `mic`, `video`, `screen` and `hand`, and the room applies the matching `presence`
    /// `deaf-on`/`deaf-off` like every other toggle.
    Deaf {
        /// The new state.
        state: OnOff,
    },
    /// Our own voice-activity detector says we started talking.
    Speaking,
    /// Our own voice-activity detector says we stopped talking.
    Silent,
    /// React with an emoji. Outbound carries no `member` (the sender is implicit); the server's
    /// rebroadcast adds it.
    React {
        /// Who reacted, present only on the inbound broadcast.
        member: Option<String>,
        /// The emoji.
        emoji: String,
    },
    /// Ask to promote `target` to publisher, in a `$` room. Client to server.
    ///
    /// Only the room's first streamer may do this, and self-demotion is always allowed, but that
    /// rule is enforced only by the server: nothing stops a client from sending this frame
    /// regardless.
    Promote {
        /// The member to promote.
        target: String,
    },
    /// Ask to demote `target` back to viewer, in a `$` room. Client to server.
    Demote {
        /// The member to demote.
        target: String,
    },
    /// The server's authoritative answer to a `promote` or `demote`. Server to client.
    Role {
        /// Whose role changed.
        member: String,
        /// Their new role.
        role: Role,
    },
    /// The server rejected the last request.
    Error {
        /// A human-readable reason, when the server gave one.
        error: Option<String>,
    },
}

impl Signal {
    /// Encode this frame as the JSON object that travels on the wire.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.to_json_value().write(&mut out);
        out
    }

    /// Decode one wire JSON object into a frame.
    ///
    /// Returns `None` for text that is not valid JSON, an object missing a field its `type`
    /// requires, or a `type` this module does not know.
    pub fn from_json(text: &str) -> Option<Self> {
        Self::from_value(&Json::parse(text)?)
    }

    /// The session description an offer or an answer carries.
    pub(crate) fn sdp(&self) -> Option<&str> {
        match self {
            Signal::Offer { sdp, .. } | Signal::Answer { sdp, .. } => Some(sdp),
            _ => None,
        }
    }

    /// The same offer or answer with another session description in it.
    pub(crate) fn with_sdp(self, sdp: String) -> Option<Self> {
        match self {
            Signal::Offer { tracks, .. } => Some(Signal::Offer { sdp, tracks }),
            Signal::Answer { tracks, .. } => Some(Signal::Answer { sdp, tracks }),
            _ => None,
        }
    }

    /// The JSON of one part of a session description too large for one line.
    pub(crate) fn part_json(&self, sdp: &str, chunk: &ChunkMeta) -> String {
        let (kind, _) = self.wire_fields();
        let mut out = String::new();
        obj(alloc::vec![
            ("type", Json::Str(kind.to_string())),
            ("sdp", Json::Str(sdp.to_string())),
            ("id", Json::Str(chunk.id.clone())),
            ("seq", Json::Num(i64::from(chunk.seq))),
            ("total", Json::Num(i64::from(chunk.total))),
        ])
        .write(&mut out);
        out
    }

    fn to_json_value(&self) -> Json {
        let (kind, mut fields) = self.wire_fields();
        fields.insert(0, ("type".to_string(), Json::Str(kind.to_string())));
        Json::Object(fields)
    }

    fn wire_fields(&self) -> (&'static str, Vec<(String, Json)>) {
        match self {
            Signal::Join { channel } => ("join", channel_fields(channel)),
            Signal::Leave { channel } => ("leave", channel_fields(channel)),
            Signal::Joined {
                members,
                mode,
                role,
                streamers,
                turn,
                tracks,
            } => (
                "joined",
                joined_fields(
                    members,
                    *mode,
                    *role,
                    streamers.as_deref(),
                    turn.as_ref(),
                    tracks.as_deref(),
                ),
            ),
            Signal::Offer { sdp, tracks } => ("offer", sdp_fields(sdp, tracks.as_deref())),
            Signal::Answer { sdp, tracks } => ("answer", sdp_fields(sdp, tracks.as_deref())),
            Signal::Ice {
                cand,
                mid,
                mlineidx,
            } => ("ice", ice_fields(cand, mid.as_deref(), *mlineidx)),
            Signal::Presence {
                member,
                state,
                kind,
                role,
            } => ("presence", presence_fields(member, *state, *kind, *role)),
            Signal::Mic { state } => ("mic", state_field(*state)),
            Signal::Video { state } => ("video", state_field(*state)),
            Signal::Screen { state } => ("screen", state_field(*state)),
            Signal::Hand { state } => ("hand", state_field(*state)),
            Signal::Deaf { state } => ("deaf", state_field(*state)),
            Signal::Speaking => ("speaking", literal_state_field("speaking")),
            Signal::Silent => ("silent", literal_state_field("silent")),
            Signal::React { member, emoji } => ("react", react_fields(member.as_deref(), emoji)),
            Signal::Promote { target } => ("promote", target_fields(target)),
            Signal::Demote { target } => ("demote", target_fields(target)),
            Signal::Role { member, role } => ("role", role_fields(member, *role)),
            Signal::Error { error } => ("error", error_fields(error.as_deref())),
        }
    }

    fn from_value(value: &Json) -> Option<Self> {
        let kind = value.field("type")?.as_str()?;
        match kind {
            "join" => Some(Signal::Join {
                channel: field_string(value, "channel")?,
            }),
            "leave" => Some(Signal::Leave {
                channel: field_string(value, "channel")?,
            }),
            "joined" => Some(decode_joined(value)),
            "offer" => Some(Signal::Offer {
                sdp: field_string(value, "sdp")?,
                tracks: value.field("tracks").and_then(decode_tracks),
            }),
            "answer" => Some(Signal::Answer {
                sdp: field_string(value, "sdp")?,
                tracks: value.field("tracks").and_then(decode_tracks),
            }),
            "ice" => decode_ice(value),
            "presence" => decode_presence(value),
            "mic" => Some(Signal::Mic {
                state: decode_on_off(value)?,
            }),
            "video" => Some(Signal::Video {
                state: decode_on_off(value)?,
            }),
            "screen" => Some(Signal::Screen {
                state: decode_on_off(value)?,
            }),
            "hand" => Some(Signal::Hand {
                state: decode_on_off(value)?,
            }),
            "deaf" => Some(Signal::Deaf {
                state: decode_on_off(value)?,
            }),
            "speaking" => Some(Signal::Speaking),
            "silent" => Some(Signal::Silent),
            "react" => decode_react(value),
            "promote" => Some(Signal::Promote {
                target: field_string(value, "target")?,
            }),
            "demote" => Some(Signal::Demote {
                target: field_string(value, "target")?,
            }),
            "role" => decode_role(value),
            "error" => Some(Signal::Error {
                error: field_string_opt(value, "error"),
            }),
            _ => None,
        }
    }
}

fn channel_fields(channel: &str) -> Vec<(String, Json)> {
    alloc::vec![("channel".to_string(), Json::Str(channel.to_string()))]
}

fn target_fields(target: &str) -> Vec<(String, Json)> {
    alloc::vec![("target".to_string(), Json::Str(target.to_string()))]
}

fn state_field(state: OnOff) -> Vec<(String, Json)> {
    alloc::vec![("state".to_string(), Json::Str(state.wire().to_string()))]
}

fn literal_state_field(state: &str) -> Vec<(String, Json)> {
    alloc::vec![("state".to_string(), Json::Str(state.to_string()))]
}

fn role_fields(member: &str, role: Role) -> Vec<(String, Json)> {
    alloc::vec![
        ("member".to_string(), Json::Str(member.to_string())),
        ("role".to_string(), Json::Str(role.wire().to_string())),
    ]
}

fn react_fields(member: Option<&str>, emoji: &str) -> Vec<(String, Json)> {
    let mut fields = Vec::new();
    if let Some(member) = member {
        fields.push(("member".to_string(), Json::Str(member.to_string())));
    }
    fields.push(("emoji".to_string(), Json::Str(emoji.to_string())));
    fields
}

fn ice_fields(cand: &str, mid: Option<&str>, mlineidx: Option<u32>) -> Vec<(String, Json)> {
    let mut fields = alloc::vec![("cand".to_string(), Json::Str(cand.to_string()))];
    opt_field(&mut fields, "mid", mid.map(|m| Json::Str(m.to_string())));
    opt_field(
        &mut fields,
        "mlineidx",
        mlineidx.map(|n| Json::Num(i64::from(n))),
    );
    fields
}

fn presence_fields(
    member: &str,
    state: PresenceState,
    kind: Option<ToggleKind>,
    role: Option<Role>,
) -> Vec<(String, Json)> {
    let mut fields = alloc::vec![
        ("member".to_string(), Json::Str(member.to_string())),
        ("state".to_string(), Json::Str(state.wire().to_string())),
    ];
    opt_field(
        &mut fields,
        "kind",
        kind.map(|k| Json::Str(k.wire().to_string())),
    );
    opt_field(
        &mut fields,
        "role",
        role.map(|r| Json::Str(r.wire().to_string())),
    );
    fields
}

fn sdp_fields(sdp: &str, tracks: Option<&[TrackHint]>) -> Vec<(String, Json)> {
    let mut fields = alloc::vec![("sdp".to_string(), Json::Str(sdp.to_string()))];
    opt_field(
        &mut fields,
        "tracks",
        tracks.map(|t| Json::Array(t.iter().map(TrackHint::to_json).collect())),
    );
    fields
}

fn joined_fields(
    members: &[String],
    mode: Option<RoomKind>,
    role: Option<Role>,
    streamers: Option<&[String]>,
    turn: Option<&TurnCredentials>,
    tracks: Option<&[TrackHint]>,
) -> Vec<(String, Json)> {
    let mut fields = alloc::vec![("members".to_string(), strings_json(members))];
    opt_field(
        &mut fields,
        "mode",
        mode.map(|m| Json::Str(m.wire().to_string())),
    );
    opt_field(
        &mut fields,
        "role",
        role.map(|r| Json::Str(r.wire().to_string())),
    );
    opt_field(&mut fields, "streamers", streamers.map(strings_json));
    opt_field(&mut fields, "turn", turn.map(TurnCredentials::to_json));
    opt_field(
        &mut fields,
        "tracks",
        tracks.map(|t| Json::Array(t.iter().map(TrackHint::to_json).collect())),
    );
    fields
}

fn error_fields(error: Option<&str>) -> Vec<(String, Json)> {
    let mut fields = Vec::new();
    opt_field(
        &mut fields,
        "error",
        error.map(|e| Json::Str(e.to_string())),
    );
    fields
}

fn decode_on_off(value: &Json) -> Option<OnOff> {
    OnOff::parse(&field_string(value, "state")?)
}

fn decode_joined(value: &Json) -> Signal {
    // the server leaves an empty list out, so the first person in a call gets no `members` at all
    let members = value.field("members").and_then(strings).unwrap_or_default();
    let mode = field_string_opt(value, "mode").and_then(|s| RoomKind::parse(&s));
    let role = field_string_opt(value, "role").and_then(|s| Role::parse(&s));
    let streamers = value.field("streamers").and_then(strings);
    let turn = value.field("turn").and_then(TurnCredentials::from_json);
    let tracks = value.field("tracks").and_then(decode_tracks);
    Signal::Joined {
        members,
        mode,
        role,
        streamers,
        turn,
        tracks,
    }
}

/// Every hint we can read, skipping the ones we cannot.
fn decode_tracks(value: &Json) -> Option<Vec<TrackHint>> {
    let hints = value.as_array()?;
    Some(hints.iter().filter_map(TrackHint::from_json).collect())
}

fn decode_ice(value: &Json) -> Option<Signal> {
    Some(Signal::Ice {
        cand: field_string(value, "cand")?,
        mid: field_string_opt(value, "mid"),
        mlineidx: value.field("mlineidx").and_then(Json::as_u32),
    })
}

fn decode_presence(value: &Json) -> Option<Signal> {
    Some(Signal::Presence {
        member: field_string(value, "member")?,
        state: PresenceState::parse(&field_string(value, "state")?),
        kind: field_string_opt(value, "kind").and_then(|s| ToggleKind::parse(&s)),
        role: field_string_opt(value, "role").and_then(|s| Role::parse(&s)),
    })
}

fn decode_react(value: &Json) -> Option<Signal> {
    Some(Signal::React {
        member: field_string_opt(value, "member"),
        emoji: field_string(value, "emoji")?,
    })
}

fn decode_role(value: &Json) -> Option<Signal> {
    Some(Signal::Role {
        member: field_string(value, "member")?,
        role: Role::parse(&field_string(value, "role")?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn() -> TurnCredentials {
        TurnCredentials {
            urls: alloc::vec!["turn:relay.obby.chat:3478".to_string()],
            username: "user1".to_string(),
            password: "pass1".to_string(),
        }
    }

    #[test]
    fn join_and_leave_round_trip_with_only_a_channel() {
        let join = Signal::Join {
            channel: "#general".to_string(),
        };
        assert_eq!(join.to_json(), r##"{"type":"join","channel":"#general"}"##);
        assert_eq!(Signal::from_json(&join.to_json()), Some(join));

        let leave = Signal::Leave {
            channel: "^voice".to_string(),
        };
        assert_eq!(leave.to_json(), r#"{"type":"leave","channel":"^voice"}"#);
        assert_eq!(Signal::from_json(&leave.to_json()), Some(leave));
    }

    #[test]
    fn joined_round_trips_with_every_optional_field_present() {
        let joined = Signal::Joined {
            members: alloc::vec!["alice".to_string(), "bob".to_string()],
            mode: Some(RoomKind::Stream),
            role: Some(Role::Publisher),
            streamers: Some(alloc::vec!["alice".to_string()]),
            turn: Some(turn()),
            tracks: Some(alloc::vec![TrackHint {
                track_id: "t1".to_string(),
                member: "alice".to_string(),
                kind: "audio".to_string(),
                mid: Some("0".to_string()),
            }]),
        };
        let json = joined.to_json();
        assert!(json.starts_with(r#"{"type":"joined","members":["alice","bob"]"#));
        assert!(json.contains(r#""mode":"stream""#));
        assert!(json.contains(r#""role":"streamer""#));
        assert!(json.contains(r#""streamers":["alice"]"#));
        assert!(json.contains(
            r#""turn":{"urls":["turn:relay.obby.chat:3478"],"username":"user1","password":"pass1"}"#
        ));
        assert!(
            json.contains(
                r#""tracks":[{"track_id":"t1","member":"alice","kind":"audio","mid":"0"}]"#
            )
        );
        assert_eq!(Signal::from_json(&json), Some(joined));
    }

    #[test]
    fn joined_round_trips_with_every_optional_field_absent() {
        let joined = Signal::Joined {
            members: alloc::vec!["alice".to_string()],
            mode: None,
            role: None,
            streamers: None,
            turn: None,
            tracks: None,
        };
        assert_eq!(joined.to_json(), r#"{"type":"joined","members":["alice"]}"#);
        assert_eq!(Signal::from_json(&joined.to_json()), Some(joined));
    }

    #[test]
    fn offer_and_answer_round_trip() {
        let offer = Signal::Offer {
            sdp: "v=0\r\no=- 0 0 IN IP4 0.0.0.0\r\n".to_string(),
            tracks: None,
        };
        assert_eq!(Signal::from_json(&offer.to_json()), Some(offer));

        let answer = Signal::Answer {
            sdp: "v=0\r\n".to_string(),
            tracks: None,
        };
        assert_eq!(Signal::from_json(&answer.to_json()), Some(answer));
    }

    #[test]
    fn a_part_of_a_description_keeps_its_place_in_it() {
        let whole = Signal::Offer {
            sdp: "partial-sdp".to_string(),
            tracks: None,
        };
        let chunk = ChunkMeta {
            id: "abc123".to_string(),
            seq: 1,
            total: 3,
        };
        let json = whole.part_json("partial-sdp", &chunk);
        assert_eq!(
            json,
            r#"{"type":"offer","sdp":"partial-sdp","id":"abc123","seq":1,"total":3}"#
        );
        let frame = Frame::from_json(&json).expect("a part is a frame");
        assert_eq!(frame.signal, whole);
        assert_eq!(frame.chunk, Some(chunk));
        assert_eq!(
            Frame::from_json(r#"{"type":"offer","sdp":"a","id":"abc123"}"#),
            None,
            "a part without a place must not pass for a whole description"
        );
    }

    #[test]
    fn ice_round_trips_with_and_without_mid() {
        let with_mid = Signal::Ice {
            cand: "candidate:1 1 UDP 1 1.2.3.4 5 typ host".to_string(),
            mid: Some("0".to_string()),
            mlineidx: Some(0),
        };
        assert_eq!(Signal::from_json(&with_mid.to_json()), Some(with_mid));

        let without_mid = Signal::Ice {
            cand: "candidate:1 1 UDP 1 1.2.3.4 5 typ host".to_string(),
            mid: None,
            mlineidx: None,
        };
        assert_eq!(
            without_mid.to_json(),
            r#"{"type":"ice","cand":"candidate:1 1 UDP 1 1.2.3.4 5 typ host"}"#
        );
        assert_eq!(Signal::from_json(&without_mid.to_json()), Some(without_mid));
    }

    #[test]
    fn presence_round_trips_all_three_shapes() {
        let membership = Signal::Presence {
            member: "bob".to_string(),
            state: PresenceState::Joined,
            kind: None,
            role: Some(Role::Viewer),
        };
        assert_eq!(
            membership.to_json(),
            r#"{"type":"presence","member":"bob","state":"joined","role":"viewer"}"#
        );
        assert_eq!(Signal::from_json(&membership.to_json()), Some(membership));

        let toggle = Signal::Presence {
            member: "bob".to_string(),
            state: PresenceState::On,
            kind: Some(ToggleKind::Mic),
            role: None,
        };
        assert_eq!(
            toggle.to_json(),
            r#"{"type":"presence","member":"bob","state":"on","kind":"mic"}"#
        );
        assert_eq!(Signal::from_json(&toggle.to_json()), Some(toggle));

        let activity = Signal::Presence {
            member: "bob".to_string(),
            state: PresenceState::DeafOn,
            kind: None,
            role: None,
        };
        assert_eq!(
            activity.to_json(),
            r#"{"type":"presence","member":"bob","state":"deaf-on"}"#
        );
        assert_eq!(Signal::from_json(&activity.to_json()), Some(activity));
    }

    #[test]
    fn the_six_toggle_intents_round_trip() {
        let frames = [
            Signal::Mic { state: OnOff::On },
            Signal::Video { state: OnOff::Off },
            Signal::Screen { state: OnOff::On },
            Signal::Hand { state: OnOff::On },
            Signal::Speaking,
            Signal::Silent,
        ];
        for frame in frames {
            assert_eq!(Signal::from_json(&frame.to_json()), Some(frame));
        }
    }

    #[test]
    fn deaf_is_a_real_outbound_frame_not_only_a_local_flag() {
        let deafen = Signal::Deaf { state: OnOff::On };
        assert_eq!(deafen.to_json(), r#"{"type":"deaf","state":"on"}"#);
        assert_eq!(Signal::from_json(&deafen.to_json()), Some(deafen));
    }

    #[test]
    fn react_round_trips_outbound_and_inbound_shapes() {
        let outbound = Signal::React {
            member: None,
            emoji: "👍".to_string(),
        };
        assert_eq!(outbound.to_json(), r#"{"type":"react","emoji":"👍"}"#);
        assert_eq!(Signal::from_json(&outbound.to_json()), Some(outbound));

        let inbound = Signal::React {
            member: Some("carol".to_string()),
            emoji: "👍".to_string(),
        };
        assert_eq!(
            inbound.to_json(),
            r#"{"type":"react","member":"carol","emoji":"👍"}"#
        );
        assert_eq!(Signal::from_json(&inbound.to_json()), Some(inbound));
    }

    #[test]
    fn promote_demote_and_role_round_trip() {
        let promote = Signal::Promote {
            target: "bob".to_string(),
        };
        assert_eq!(Signal::from_json(&promote.to_json()), Some(promote));

        let demote = Signal::Demote {
            target: "bob".to_string(),
        };
        assert_eq!(Signal::from_json(&demote.to_json()), Some(demote));

        let role = Signal::Role {
            member: "bob".to_string(),
            role: Role::Publisher,
        };
        assert_eq!(
            role.to_json(),
            r#"{"type":"role","member":"bob","role":"streamer"}"#
        );
        assert_eq!(Signal::from_json(&role.to_json()), Some(role));
    }

    #[test]
    fn error_round_trips_with_and_without_a_reason() {
        let with_reason = Signal::Error {
            error: Some("room is full".to_string()),
        };
        assert_eq!(
            with_reason.to_json(),
            r#"{"type":"error","error":"room is full"}"#
        );
        assert_eq!(Signal::from_json(&with_reason.to_json()), Some(with_reason));

        let without_reason = Signal::Error { error: None };
        assert_eq!(without_reason.to_json(), r#"{"type":"error"}"#);
        assert_eq!(
            Signal::from_json(&without_reason.to_json()),
            Some(without_reason)
        );
    }

    #[test]
    fn unknown_frame_types_decode_to_none() {
        assert_eq!(Signal::from_json(r#"{"type":"nonsense"}"#), None);
    }

    #[test]
    fn malformed_json_decodes_to_none() {
        assert_eq!(Signal::from_json("not json"), None);
        assert_eq!(Signal::from_json(r#"{"type":"join""#), None);
        assert_eq!(Signal::from_json(r##"{"channel":"#general"}"##), None);
    }
}
