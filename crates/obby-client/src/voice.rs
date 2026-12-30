//! Voice signalling: the `obsidianirc/rtc` frame types and their JSON.
//!
//! `RTCPeerConnection`, codecs and `getUserMedia` never appear here; an `sdp` value is an opaque
//! string we never parse. `call.rs` decides what a frame means for the call we are in.
//!
//! The published <https://github.com/obbyworld/extensions/blob/main/voice.md> documents 9 of the
//! 19 frame types actually on the wire, so [`Signal`] follows the wire. We write only the frames a
//! client sends and read only the ones the server does. The JSON is by hand, because this crate has
//! no JSON library in its dependency graph, and the `serde` derives give a host our own shape of a
//! frame, which differs from the wire's.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::json::{Json, field_string};

/// The tag a frame rides on. It is a server tag, so only the server can attach one: we send ours on
/// a TAGMSG to the room, and every frame we read was vetted by the server.
pub(crate) const RTC_TAG: &str = "obsidianirc/rtc";

/// One JSON object being written, a field at a time.
struct Object(String);

impl Object {
    fn new(kind: &str) -> Self {
        Self("{".to_string()).text("type", kind)
    }

    fn key(&mut self, key: &str) {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        write_json_string(key, &mut self.0);
        self.0.push(':');
    }

    fn text(mut self, key: &str, value: &str) -> Self {
        self.key(key);
        write_json_string(value, &mut self.0);
        self
    }

    fn number(mut self, key: &str, value: u32) -> Self {
        self.key(key);
        self.0.push_str(&value.to_string());
        self
    }

    fn close(mut self) -> String {
        self.0.push('}');
        self.0
    }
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
    match value.field(key)? {
        Json::Num(n) => u32::try_from(*n).ok(),
        _ => None,
    }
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
    fn parse(text: &str) -> Option<Self> {
        match text {
            "voice" => Some(RoomKind::Publish),
            "stream" => Some(RoomKind::Stream),
            _ => None,
        }
    }

    /// The kind of call a channel's own name says it holds, or `None` for a plain text channel.
    pub(crate) fn of(channel: &str) -> Option<Self> {
        match channel.chars().next()? {
            '^' => Some(RoomKind::Publish),
            '$' => Some(RoomKind::Stream),
            _ => None,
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
/// One wire `type: "presence"` carries three shapes: a membership change (`Joined`/`Left`), a toggle
/// (`On`/`Off`, read together with [`Signal::Presence`]'s `kind`), or an activity flag
/// (`Speaking`/`Silent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "VoicePresence"))]
pub enum PresenceState {
    /// `member` joined the room.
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
    /// A state newer than this engine. `member` is in the call all the same.
    Unknown,
}

impl PresenceState {
    fn parse(text: &str) -> Self {
        match text {
            "joined" => PresenceState::Joined,
            "left" => PresenceState::Left,
            "on" => PresenceState::On,
            "off" => PresenceState::Off,
            "speaking" => PresenceState::Speaking,
            "silent" => PresenceState::Silent,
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
/// Every variant is one JSON object's `type`. What we ask for and what the server announces are
/// distinct frames on the wire, so they are distinct here: `mic`, `video`, `screen`, `hand`, `deaf`,
/// `speaking` and `silent` come back as `presence`, and `promote` and `demote` as `role`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "VoiceSignal"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Signal {
    /// Join the call in the channel. Client to server.
    Join,
    /// Leave the call in the channel. Client to server.
    Leave,
    /// The server admitted us to the room. Server to client.
    Joined {
        /// The nick of everyone who was in the call before us.
        members: Vec<String>,
        /// Who may publish. The server always says.
        mode: Option<RoomKind>,
        /// The role granted to us. The server always says.
        role: Option<Role>,
        /// Who may publish now. The server always says.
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
        /// The role granted, when `state` is [`PresenceState::Joined`].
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
    /// The JSON of a frame we send about the call in `channel`.
    ///
    /// `None` for one that is the server's to send, and for an offer or an answer, which
    /// [`Self::description_json`] writes.
    pub(crate) fn to_json(&self, channel: &str) -> Option<String> {
        let toggle = |kind, state: &OnOff| Object::new(kind).text("state", state.wire());
        let object = match self {
            Signal::Join => Object::new("join").text("channel", channel),
            Signal::Leave => Object::new("leave").text("channel", channel),
            Signal::Ice {
                cand,
                mid,
                mlineidx,
            } => {
                let mut ice = Object::new("ice").text("cand", cand);
                if let Some(mid) = mid {
                    ice = ice.text("mid", mid);
                }
                if let Some(index) = mlineidx {
                    ice = ice.number("mlineidx", *index);
                }
                ice
            }
            Signal::Mic { state } => toggle("mic", state),
            Signal::Video { state } => toggle("video", state),
            Signal::Screen { state } => toggle("screen", state),
            Signal::Hand { state } => toggle("hand", state),
            Signal::Deaf { state } => toggle("deaf", state),
            Signal::Speaking => Object::new("speaking").text("state", "speaking"),
            Signal::Silent => Object::new("silent").text("state", "silent"),
            Signal::React { emoji, .. } => Object::new("react").text("emoji", emoji),
            Signal::Promote { target } => Object::new("promote").text("target", target),
            Signal::Demote { target } => Object::new("demote").text("target", target),
            Signal::Offer { .. }
            | Signal::Answer { .. }
            | Signal::Joined { .. }
            | Signal::Presence { .. }
            | Signal::Role { .. }
            | Signal::Error { .. } => return None,
        };
        Some(object.close())
    }

    /// The JSON of an offer or an answer that carries this session description, or one part of it.
    pub(crate) fn description_json(&self, sdp: &str, chunk: Option<&ChunkMeta>) -> String {
        let kind = match self {
            Signal::Offer { .. } => "offer",
            _ => "answer",
        };
        let mut object = Object::new(kind).text("sdp", sdp);
        if let Some(chunk) = chunk {
            object = object
                .text("id", &chunk.id)
                .number("seq", chunk.seq)
                .number("total", chunk.total);
        }
        object.close()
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

    /// Read a frame the server sends. `None` when it is not one, or misses a field it needs.
    fn from_value(value: &Json) -> Option<Self> {
        match value.field("type")?.as_str()? {
            "joined" => Some(decode_joined(value)),
            "offer" => Some(Signal::Offer {
                sdp: field_string(value, "sdp")?,
                tracks: value.field("tracks").and_then(decode_tracks),
            }),
            "answer" => Some(Signal::Answer {
                sdp: field_string(value, "sdp")?,
                tracks: value.field("tracks").and_then(decode_tracks),
            }),
            "ice" => Some(Signal::Ice {
                cand: field_string(value, "cand")?,
                mid: field_string_opt(value, "mid"),
                mlineidx: field_u32(value, "mlineidx"),
            }),
            "presence" => decode_presence(value),
            "react" => Some(Signal::React {
                member: field_string_opt(value, "member"),
                emoji: field_string(value, "emoji")?,
            }),
            "role" => Some(Signal::Role {
                member: field_string(value, "member")?,
                role: Role::parse(&field_string(value, "role")?)?,
            }),
            "error" => Some(Signal::Error {
                error: field_string_opt(value, "error"),
            }),
            _ => None,
        }
    }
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

fn decode_presence(value: &Json) -> Option<Signal> {
    Some(Signal::Presence {
        member: field_string(value, "member")?,
        state: PresenceState::parse(&field_string(value, "state")?),
        kind: field_string_opt(value, "kind").and_then(|s| ToggleKind::parse(&s)),
        role: field_string_opt(value, "role").and_then(|s| Role::parse(&s)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Option<Signal> {
        Frame::from_json(json).map(|frame| frame.signal)
    }

    #[test]
    fn each_frame_we_send_has_the_shape_the_server_reads() {
        let (on, off) = (OnOff::On, OnOff::Off);
        let target = || "bob".to_string();
        let cand = || "candidate:1".to_string();
        let frames = [
            (Signal::Join, r#"{"type":"join","channel":"^c"}"#),
            (Signal::Leave, r#"{"type":"leave","channel":"^c"}"#),
            (Signal::Mic { state: on }, r#"{"type":"mic","state":"on"}"#),
            (
                Signal::Video { state: off },
                r#"{"type":"video","state":"off"}"#,
            ),
            (
                Signal::Screen { state: on },
                r#"{"type":"screen","state":"on"}"#,
            ),
            (
                Signal::Hand { state: on },
                r#"{"type":"hand","state":"on"}"#,
            ),
            (
                Signal::Deaf { state: on },
                r#"{"type":"deaf","state":"on"}"#,
            ),
            (
                Signal::Speaking,
                r#"{"type":"speaking","state":"speaking"}"#,
            ),
            (Signal::Silent, r#"{"type":"silent","state":"silent"}"#),
            (
                Signal::React {
                    member: None,
                    emoji: "👍".to_string(),
                },
                r#"{"type":"react","emoji":"👍"}"#,
            ),
            (
                Signal::Promote { target: target() },
                r#"{"type":"promote","target":"bob"}"#,
            ),
            (
                Signal::Demote { target: target() },
                r#"{"type":"demote","target":"bob"}"#,
            ),
            (
                Signal::Ice {
                    cand: cand(),
                    mid: Some("0".to_string()),
                    mlineidx: Some(1),
                },
                r#"{"type":"ice","cand":"candidate:1","mid":"0","mlineidx":1}"#,
            ),
            (
                Signal::Ice {
                    cand: cand(),
                    mid: None,
                    mlineidx: None,
                },
                r#"{"type":"ice","cand":"candidate:1"}"#,
            ),
        ];
        for (signal, json) in frames {
            assert_eq!(signal.to_json("^c").as_deref(), Some(json));
        }
    }

    #[test]
    fn a_frame_only_the_server_sends_is_never_written() {
        let frames = [
            r#"{"type":"joined"}"#,
            r#"{"type":"presence","member":"bob","state":"joined"}"#,
            r#"{"type":"role","member":"bob","role":"viewer"}"#,
            r#"{"type":"error"}"#,
        ];
        for json in frames {
            let signal = read(json).expect("the server sends it");
            assert_eq!(signal.to_json("^c"), None, "{json}");
        }
    }

    #[test]
    fn joined_keeps_everything_the_server_says() {
        let json = r#"{"type":"joined","channel":"$c","turn":{"username":"u","password":"p","urls":["turn:relay.example.org"],"ttl":21600},"mode":"stream","role":"streamer","members":["alice","bob"],"streamers":["alice"],"tracks":[{"track_id":"t1","member":"alice","kind":"audio","mid":"0"}]}"#;
        let joined = Signal::Joined {
            members: alloc::vec!["alice".to_string(), "bob".to_string()],
            mode: Some(RoomKind::Stream),
            role: Some(Role::Publisher),
            streamers: Some(alloc::vec!["alice".to_string()]),
            turn: Some(TurnCredentials {
                urls: alloc::vec!["turn:relay.example.org".to_string()],
                username: "u".to_string(),
                password: "p".to_string(),
            }),
            tracks: Some(alloc::vec![TrackHint {
                track_id: "t1".to_string(),
                member: "alice".to_string(),
                kind: "audio".to_string(),
                mid: Some("0".to_string()),
            }]),
        };
        assert_eq!(read(json), Some(joined));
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
        let json = whole.description_json("partial-sdp", Some(&chunk));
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
    fn a_presence_reads_as_membership_toggle_or_activity() {
        let presence = |state, kind, role| {
            Some(Signal::Presence {
                member: "bob".to_string(),
                state,
                kind,
                role,
            })
        };
        assert_eq!(
            read(r#"{"type":"presence","member":"bob","state":"joined","role":"viewer"}"#),
            presence(PresenceState::Joined, None, Some(Role::Viewer))
        );
        assert_eq!(
            read(r#"{"type":"presence","member":"bob","state":"on","kind":"mic"}"#),
            presence(PresenceState::On, Some(ToggleKind::Mic), None)
        );
        assert_eq!(
            read(r#"{"type":"presence","member":"bob","state":"speaking","kind":"speaking"}"#),
            presence(PresenceState::Speaking, None, None)
        );
    }

    #[test]
    fn what_is_not_a_whole_frame_reads_as_nothing() {
        for json in [
            "not json",
            r#"{"type":"ice""#,
            r#"{"type":"ice"}"#,
            r#"{"type":"role","member":"bob","role":"king"}"#,
            r#"{"sdp":"v=0"}"#,
        ] {
            assert_eq!(read(json), None, "{json}");
        }
    }
}
