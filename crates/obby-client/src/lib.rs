//! The Obby client engine.
//!
//! One [`Client`] is one connection. It owns the registration state machine, the negotiated
//! capabilities and the client model. It opens no socket, reads no clock and renders nothing: the
//! host pushes bytes and time in, and drains bytes and events out.
//!
//! ```
//! use obby_client::{Client, Config, Event, Now};
//!
//! let mut client = Client::new(Config::new("mynick"));
//! let now = Now {
//!     monotonic_ms: 0,
//!     unix_ms: 1_788_688_770_000,
//! };
//! client.handle_connected(true, now);
//!
//! // whatever the host wrote is now waiting to go on the wire
//! let first = client.poll_transmit().expect("registration starts on connect");
//! assert!(first.starts_with(b"CAP LS 302"));
//!
//! client.handle_bytes(b":irc.example.org CAP * LS :sasl multi-prefix\r\n", now);
//! client.handle_bytes(b":irc.example.org CAP * ACK :multi-prefix\r\n", now);
//! assert!(matches!(client.poll_event(), Some(Event::CapabilitiesAcknowledged { .. })));
//! ```

#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

mod attention;
mod batch;
#[cfg(feature = "voice")]
mod call;
mod caps;
mod client;
mod command;
#[cfg(feature = "e2ee")]
mod e2ee;
#[cfg(feature = "obby")]
mod extensions;
#[cfg(feature = "serde")]
mod input;
#[cfg(feature = "obby")]
mod json;
mod model;
mod monitor;
mod random;
#[cfg(feature = "voice")]
mod room;
mod sasl;
mod scram;
#[cfg(feature = "voice")]
mod sdp;
mod secret;
mod session;
mod timer;
#[cfg(feature = "voice")]
mod turn;
#[cfg(feature = "voice")]
mod voice;
mod wall_clock;

#[cfg(feature = "voice")]
pub use call::CallEnd;
pub use caps::{Capabilities, Capability, WANTED_CAPS};
#[cfg(feature = "obby")]
pub use client::Services;
pub use client::{
    Abilities, AccountUpdate, Allowed, BouncerNetwork, BouncerRequest, Client, ClientState, Config,
    ConnectionPhase, Event, ExtendedBans, Invitation, ListedChannel, ListedMask, LoginAnswer,
    LoginStep, MemberDetails, NamedMode, NamedModeKind, Persistence, PersistenceStatus, RankRight,
    Refusal, Registration, SavedTarget, SendFailure, Severity, TargetSummary, TwoFactorKind,
    TwoFactorRequest, TwoFactorUpdate, Watched,
};
pub use command::{Command, HistoryPoint, HistoryRange, SendKind, SendOptions, TypingState};
#[cfg(feature = "e2ee")]
pub use e2ee::{
    EncryptedFile, EncryptionAction, EncryptionProblem, EncryptionState, FileError, KeysProblem,
    MAX_FILE_BYTES, SavedIdentity, SavedKeys, SavedPeer, SealedFile, WithheldReason, decrypt_file,
};
#[cfg(feature = "obby")]
pub use extensions::{
    Bot, BotChange, BotCommand, BotInvocation, BotOption, BotOptionKind, BotOptionProblem,
    BotStatus, BotTransport, LinkPreview, PRIVILEGED_COMMANDS, is_privileged,
};
#[cfg(feature = "serde")]
pub use input::{InputError, from_json};
#[cfg(feature = "e2ee")]
pub use model::MessageEncryption;
pub use model::{
    Channel, ChatMessage, Conversation, DEFAULT_RETENTION, LinkEncryption, LocalUser, Member,
    Membership, MessageKey, MessageKind, MessageLog, Model, Person, ReadMarker, Redaction, Whois,
    WhoisSession,
};
#[cfg(feature = "voice")]
pub use room::{VoiceParticipant, VoiceRoom};
pub use sasl::{SaslCredentials, SaslFailure, TokenKind};
pub use secret::Secret;
pub use session::{HistoryEdit, MessageEdit, ModelChange, Parted};
pub use timer::Now;
#[cfg(feature = "voice")]
pub use voice::{
    OnOff, TurnCredentials, VoicePresence, VoiceRole, VoiceRoomKind, VoiceSignal, VoiceToggle,
    VoiceTrackHint,
};

pub use obby_proto as proto;
