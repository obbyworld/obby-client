//! The connection engine.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{Casemapping, Isupport, RawMessage};

use crate::batch::Batches;
use crate::caps::Capabilities;
#[cfg(doc)]
use crate::command::{Command, HistoryRange, SendOptions};
use crate::model::{ChatMessage, Model};
use crate::monitor::WatchList;
use crate::random::Random;
use crate::sasl::{SaslCredentials, SaslFailure};
use crate::secret::Secret;
use crate::session::{self, HistoryEdit, ModelChange};
use crate::timer::{DEAD_LINK_MS, Deadline, Now, Timers};
use crate::wall_clock::WallClock;

mod abilities;
mod account;
#[cfg(feature = "obby")]
mod bots;
mod bouncer;
#[cfg(feature = "voice")]
mod calls;
mod caught_up;
mod checks;
mod commands;
mod compose;
#[cfg(feature = "e2ee")]
mod encryption;
#[cfg(all(test, feature = "e2ee"))]
mod encryption_tests;
mod events;
mod extended_bans;
mod history;
mod inbound;
mod link;
mod listings;
mod login;
mod markers;
mod named_modes;
mod nick;

#[cfg(feature = "serde")]
fn nick<'de, D: serde::Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    use serde::{Deserialize as _, de::Error as _};
    let nick = String::deserialize(value)?;
    if checks::is_name(&nick) {
        Ok(nick)
    } else {
        Err(D::Error::custom("not a nick"))
    }
}
mod pacing;
mod persistence;
#[cfg(feature = "obby")]
mod push;
mod pushed;
mod reads;
mod registration;
mod request;
mod resume;
mod rights;
mod sending;
#[cfg(feature = "obby")]
mod services;
#[cfg(test)]
mod testing;

pub use abilities::Abilities;
use account::AccountRequests;
pub use account::{AccountUpdate, Registration, TwoFactorKind, TwoFactorRequest, TwoFactorUpdate};
pub use bouncer::{BouncerNetwork, BouncerRequest};
use caught_up::CatchingUp;
use events::Events;
pub use extended_bans::ExtendedBans;
use history::History;
use inbound::PendingJoins;
use link::Link;
use listings::Listings;
pub use listings::{Invitation, ListedChannel, ListedMask};
use login::Login;
pub use login::{LoginAnswer, LoginStep};
use markers::Markers;
use named_modes::NamedModes;
pub use named_modes::{NamedMode, NamedModeKind};
use pacing::{Lane, Pacer};
pub use persistence::{Persistence, PersistenceStatus};
pub use reads::{ClientState, TargetSummary, Watched};
pub use request::Refusal;
pub use resume::SavedTarget;
pub use rights::{Allowed, MemberDetails, RankRight};
pub use sending::SendFailure;
use sending::Sending;
#[cfg(feature = "obby")]
pub use services::Services;

/// How far the connection has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ConnectionPhase {
    /// No transport yet. Nothing has been written.
    Disconnected,
    /// The transport is up and capability negotiation is running.
    Negotiating,
    /// Capabilities are settled, `CAP END` and the registration lines are sent, waiting for `001`.
    Registering,
    /// `001` arrived. The connection is usable.
    Registered,
}

/// What a host needs to give the engine before it can connect.
///
/// Every field but the nick has a default, so a host deserialising one only has to supply what it
/// actually cares about. An empty username or realname is filled in from the nick.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Config {
    /// The nick to register with.
    #[cfg_attr(feature = "serde", serde(deserialize_with = "nick"))]
    pub nick: String,
    /// The username sent in `USER`. Defaults to the nick.
    #[cfg_attr(feature = "ts", ts(as = "Option<String>"))]
    #[cfg_attr(
        feature = "serde",
        serde(default, deserialize_with = "crate::command::null_as_default")
    )]
    pub username: String,
    /// The realname sent in `USER`. Defaults to the nick.
    #[cfg_attr(feature = "ts", ts(as = "Option<String>"))]
    #[cfg_attr(
        feature = "serde",
        serde(default, deserialize_with = "crate::command::null_as_default")
    )]
    pub realname: String,
    /// The server password, sent as `PASS` before anything else.
    pub password: Option<Secret>,
    /// What to log in with. With this set the connection has an account or it stops.
    pub sasl: Option<SaslCredentials>,
    /// An account to register on the way in. While this is set, [`Self::sasl`] waits.
    ///
    /// Once [`AccountUpdate::Registered`] says that the account exists, the host clears this and
    /// sets the login.
    pub register: Option<Registration>,
    /// The bouncer's network this connection is for, from [`BouncerNetwork::id`]. The bouncer keeps
    /// its channels, so a reconnect joins none.
    pub bouncer_network: Option<String>,
    /// Send passwords and tokens over a link that is not encrypted, for a server the person said
    /// they trust that way.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>"))]
    #[cfg_attr(
        feature = "serde",
        serde(default, deserialize_with = "crate::command::null_as_default")
    )]
    pub allow_insecure_login: bool,
    /// How many messages each channel and conversation keeps.
    #[cfg_attr(feature = "ts", ts(as = "Option<usize>"))]
    #[cfg_attr(
        feature = "serde",
        serde(
            default = "default_retention",
            deserialize_with = "retention_or_default"
        )
    )]
    pub retention: usize,
    /// Nicks to fall back through when the server says ours is taken during registration.
    ///
    /// After this list we try the wanted nick with underscores, then with a number. We ask for the
    /// wanted nick again every minute, and at once when we see its owner leave it.
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>"))]
    #[cfg_attr(
        feature = "serde",
        serde(default, deserialize_with = "crate::command::null_as_default")
    )]
    pub alt_nicks: Vec<String>,
}

#[cfg(feature = "serde")]
fn default_retention() -> usize {
    crate::model::DEFAULT_RETENTION
}

#[cfg(feature = "serde")]
fn retention_or_default<'de, D: serde::Deserializer<'de>>(value: D) -> Result<usize, D::Error> {
    use serde::Deserialize as _;
    Ok(Option::deserialize(value)?.unwrap_or_else(default_retention))
}

impl Config {
    /// A config that registers with one nick and nothing else.
    pub fn new(nick: impl Into<String>) -> Self {
        let nick = nick.into();
        Self {
            username: nick.clone(),
            realname: nick.clone(),
            nick,
            password: None,
            sasl: None,
            register: None,
            bouncer_network: None,
            allow_insecure_login: false,
            retention: crate::model::DEFAULT_RETENTION,
            alt_nicks: Vec::new(),
        }
    }

    /// Fill in what a host may leave out, because some servers refuse an empty username outright.
    fn with_defaults(mut self) -> Self {
        if self.username.is_empty() {
            self.username.clone_from(&self.nick);
        }
        if self.realname.is_empty() {
            self.realname.clone_from(&self.nick);
        }
        self.alt_nicks.retain(|nick| checks::is_name(nick));
        self
    }

    /// The account these settings name. A certificate, a token and a guest name none.
    fn account(&self) -> Option<&str> {
        match (&self.sasl, &self.register) {
            (_, Some(registration)) => Some(registration.account.as_ref().unwrap_or(&self.nick)),
            (Some(credentials), None) => credentials.username(),
            (None, None) => None,
        }
    }

    /// True when these settings are for someone else than the old ones, who has other channels.
    fn leaves_identity_of(&self, old: &Self) -> bool {
        let other_account = old.account().is_some_and(|old| {
            self.account()
                .is_none_or(|new| !new.eq_ignore_ascii_case(old))
        });
        other_account || self.bouncer_network != old.bouncer_network
    }
}

/// Something the host needs to know about.
///
/// Events are drained with [`Client::poll_event`] rather than delivered through a callback, because
/// a callback needs a different lifetime, threading and re-entrancy contract in every language this
/// engine is bound into.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "ts", ts(rename = "ObbyEvent"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum Event {
    /// A capability was acknowledged, and whatever it enables is now live.
    CapabilitiesAcknowledged {
        /// The capability names, as acknowledged.
        names: Vec<String>,
    },
    /// Registration finished. `001` arrived and the nick is settled.
    Registered {
        /// The nick the server actually gave us, which may differ from the one we asked for.
        nick: String,
    },
    /// An ISUPPORT token arrived. Emitted per token so a host can react to one without diffing.
    IsupportToken {
        /// The token name, such as `CHANMODES`.
        token: String,
        /// Its value, absent for a boolean token, present and empty for `TOKEN=`.
        value: Option<String>,
    },
    /// Authentication succeeded.
    LoggedIn {
        /// The account the server logged us in as.
        account: String,
    },
    /// The server logged us out of the account.
    LoggedOut,
    /// The login needs something from the person or their device. Answer with
    /// [`Command::AnswerLogin`].
    LoginStep {
        /// What it needs.
        step: LoginStep,
    },
    /// We could not log in, so we joined nothing and stopped using this connection.
    ///
    /// [`Event::LinkDead`] follows, and no reconnect does. The host fixes the cause, with
    /// [`Client::update_config`] when it is in the settings, and calls [`Client::reconnect_now`].
    /// Only after [`SaslFailure::NotOffered`] we try again on our own.
    SaslFailed {
        /// Why it ended.
        reason: SaslFailure,
    },
    /// The server confirmed a step in the life of an account.
    ///
    /// What it refuses arrives as an [`Event::ServerReply`], and the same request with better values
    /// may follow.
    Account {
        /// The step.
        update: AccountUpdate,
    },
    /// The server told us about the account's second factors.
    TwoFactor {
        /// What it said.
        update: TwoFactorUpdate,
    },
    /// The server said whether it keeps us online while no client is connected.
    PersistenceChanged {
        /// What it said.
        status: PersistenceStatus,
    },
    /// The bouncer told us about one of its networks. The list starts empty on each connection.
    BouncerNetworkChanged {
        /// All we know of it by now.
        network: BouncerNetwork,
    },
    /// The bouncer no longer has a network.
    BouncerNetworkRemoved {
        /// Which one.
        id: String,
    },
    /// The server says which links it accepts, through `sts`.
    ///
    /// With a `port`, the host connects there over TLS from now on. While we are not registered yet,
    /// [`Event::LinkDead`] follows and then [`Event::ReconnectAfter`], as after any loss. With a `duration_s`, the host connects to this server over TLS only, for that
    /// long from now on, and forgets an earlier policy when it is 0.
    StsPolicy {
        /// The port to connect to over TLS.
        port: Option<u16>,
        /// For how many seconds this holds.
        duration_s: Option<u32>,
    },
    /// The server refused a nick and the engine is trying another.
    NickInUse {
        /// The nick that was refused.
        refused: String,
        /// What is being tried instead.
        trying: String,
    },
    /// The model changed.
    ModelChanged {
        /// What changed.
        change: ModelChange,
    },
    /// This link is of no more use, most often because it went quiet for too long. The host closes
    /// its socket, calls [`Client::handle_disconnected`] and waits for [`Event::ReconnectAfter`].
    LinkDead,
    /// Time to open a new connection. The host dials and calls [`Client::handle_connected`].
    ReconnectAfter {
        /// How long the host should wait first.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        after_ms: u64,
    },
    /// The commands the server allows us changed. Read them from [`ClientState::commands`].
    #[cfg(feature = "obby")]
    AllowedCommandsChanged,
    /// What we know about a bot changed. Read it back from [`ClientState::bots`].
    #[cfg(feature = "obby")]
    BotsChanged {
        /// The bot.
        nick: String,
    },
    /// The server minted a bearer token for one of its services.
    #[cfg(feature = "obby")]
    AuthToken {
        /// The service it is for, as the server spells it.
        service: String,
        /// Where to present it, set only for an https URL or an http one on this machine, because
        /// we hand the token to whatever this points at.
        endpoint: Option<String>,
        /// The token itself.
        token: Secret,
    },
    /// The server said where one of its services is, or took that back. Read
    /// [`ClientState::services`](crate::ClientState::services) for all of them.
    #[cfg(feature = "obby")]
    ServicesChanged,
    /// The server pushes to this address from now on.
    #[cfg(feature = "obby")]
    PushRegistered {
        /// The address.
        endpoint: String,
    },
    /// The server pushes nothing more to this address.
    #[cfg(feature = "obby")]
    PushUnregistered {
        /// The address.
        endpoint: String,
    },
    /// The server signalled the call we are in, and [`ClientState::call`] already shows it.
    ///
    /// The host handles the media plane: this carries the session descriptions and candidates it
    /// needs, and nothing that touches a track.
    #[cfg(feature = "voice")]
    Voice {
        /// The channel the call is in.
        channel: String,
        /// The frame.
        signal: crate::voice::VoiceSignal,
    },
    /// The call needs a new offer from us: create one, and send it with
    /// [`Command::SendVoiceSignal`].
    #[cfg(feature = "voice")]
    CallOfferNeeded {
        /// The channel the call is in.
        channel: String,
    },
    /// The call is over, or could not start. Close its peer connection.
    #[cfg(feature = "voice")]
    CallEnded {
        /// The channel the call was in.
        channel: String,
        /// Why.
        reason: crate::call::CallEnd,
    },
    /// How far a private chat has got towards being encrypted.
    #[cfg(feature = "e2ee")]
    EncryptionChanged {
        /// The other person.
        nick: String,
        /// Where it stands now.
        state: crate::e2ee::EncryptionState,
        /// The number of the key they use, for the user to compare with them.
        safety_number: Option<String>,
    },
    /// The keys to store have changed. The host replaces what it stored for this network.
    #[cfg(feature = "e2ee")]
    KeysChanged {
        /// Everything to store, private keys included.
        saved: crate::e2ee::SavedKeys,
    },
    /// The stored keys cannot be used, so nothing private is sent until the user decides.
    #[cfg(feature = "e2ee")]
    KeysRejected {
        /// What is wrong with them.
        reason: crate::e2ee::KeysProblem,
    },
    /// A raw line for a person whose chat is encrypted was not sent, and nothing shows it as sent.
    /// A message with an id ends in [`Event::SendFailed`] and never here.
    ///
    /// No event is no proof that it arrived. A server can swallow a text and return its echo, and
    /// without `echo-message` a line counts as sent once the host has written it.
    ///
    /// With [`crate::e2ee::WithheldReason::Unconfirmed`] it did leave, encrypted, and may have
    /// arrived, so a host that offers to send it again says so.
    #[cfg(feature = "e2ee")]
    MessageWithheld {
        /// Who it was for.
        nick: String,
        /// What it said, so the host can keep it as a draft.
        text: Secret,
        /// Why.
        reason: crate::e2ee::WithheldReason,
    },
    /// Someone started or stopped composing a message.
    TypingChanged {
        /// The channel or conversation they are composing in.
        target: String,
        /// Who.
        nick: String,
        /// True when they are composing now.
        active: bool,
    },
    /// Someone we watch came online or went offline.
    PresenceChanged {
        /// Who.
        nick: String,
        /// True when they are here now.
        online: bool,
    },
    /// The server reported the outcome of something, through `standard-replies`.
    ServerReply {
        /// How serious it is.
        severity: Severity,
        /// The command it concerns, or `*` when the server did not say.
        command: String,
        /// The machine-readable code, such as `ACCOUNT_REQUIRED_TO_CONNECT`.
        code: String,
        /// Any further parameters the server gave, before the description.
        context: Vec<String>,
        /// The human-readable description.
        text: String,
    },
    /// A message sent with [`Command::Send`] arrived. Each row it left in its chat came before this
    /// as a [`ModelChange::MessageAdded`] with the same id.
    ///
    /// For another command with an id it means that the server is done with it and did not refuse
    /// it. It can still have done less than you asked for: a server cuts a long topic, and leaves out
    /// a ban that another one covers. So show the topic, the modes, the members and the bans as they
    /// are now. Where [`ClientState::confirms_commands`](crate::ClientState::confirms_commands) is
    /// false it can also have refused in a sentence, or without a word on what it refused. A bouncer can
    /// answer our `PING` there before the server answers the command, and then a refusal comes after
    /// this as an [`Event::RawLine`].
    SendConfirmed {
        /// The host's id for it.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
    },
    /// A message sent with [`Command::Send`] did not arrive, or not all of it. The parts that did
    /// came before this as a [`ModelChange::MessageAdded`] with the same id.
    ///
    /// For another command with an id the reason is the first thing the server refused. When it
    /// refused more, each of that is an event of its own, and what it did change came before this or
    /// follows it.
    SendFailed {
        /// The host's id for it.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// Why.
        reason: SendFailure,
    },
    /// A page of history arrived, all at once.
    ///
    /// A page newer than the oldest message we hold joins the messages of the model. Any other is
    /// for the host's own store.
    HistoryPage {
        /// The host's id for the request, or nothing for messages we missed while we were away and
        /// for those a server sends unasked.
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        id: Option<u64>,
        /// The channel or person.
        target: String,
        /// The messages, oldest first, with every edit the page holds for them applied. The host may
        /// have some of them, since we ask for the edge of a page twice. Its own copy stays the
        /// right one, but for a stored one with [`pushed`](ChatMessage::pushed) and the same `msgid`:
        /// replace that one, unless it is encrypted and this one is not.
        messages: Vec<ChatMessage>,
        /// What the page says happened to messages that are not in it.
        edits: Vec<HistoryEdit>,
        /// True when the server had nothing at all, which is the end of history on that side. A
        /// page can hold no message and still not be the end.
        is_empty: bool,
        /// The page holds everything the server has after this moment, in milliseconds since the
        /// Unix epoch, and before `before_ms`. That closes what a gap says about this stretch.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        after_ms: u64,
        /// Where that stretch ends.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        before_ms: u64,
    },
    /// A page asked for with [`Command::History`] will not come.
    HistoryFailed {
        /// The host's id for the request.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// The channel or person.
        target: String,
        /// Why.
        reason: SendFailure,
    },
    /// We may have missed messages between these two moments, at the moments themselves too: a
    /// missing message can have the same time as the one next to it. It comes right before the first
    /// message behind the gap, and an [`Event::HistoryPage`] of the same stretch closes it.
    ///
    /// Ask for them with [`HistoryRange::Between`], from one millisecond before to one after,
    /// because the server leaves out both ends of what we ask for.
    HistoryGap {
        /// The channel or person.
        target: String,
        /// The time of the last message before the gap, in milliseconds since the Unix epoch.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        after_ms: u64,
        /// The time of the first message after it.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        before_ms: u64,
    },
    /// The server is done with everything we asked for by ourselves after it let us in: the channels we
    /// joined, what we missed in the chats, and how far we have read. It comes once per connection, on
    /// every server, and never when the link drops first.
    ///
    /// Something can still be missing: the server can have refused some of it or left it without an
    /// answer, and an [`Event::HistoryGap`] stays open until its page comes. What you ask for with
    /// [`Command::History`] is not part of it, since each of those ends in an event of its own. Who is in
    /// the channels, and what these people say about themselves, can come later.
    ///
    /// Behind a bouncer that passes a join on to its network, we wait up to 30 seconds for the answer.
    /// When we log in to an account only later, we ask for more after this and say nothing at the end.
    ///
    /// Store `at_ms` and give it to [`Client::restore`] when your program starts again. What you stored
    /// before this event can be newer than a message of somebody that did not come yet.
    CaughtUp {
        /// Up to when we know everybody who wrote to us, in milliseconds since the Unix epoch.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        at_ms: u64,
    },
    /// The answer to [`Command::ListMasks`], once it is complete.
    MasksListed {
        /// The channel.
        channel: String,
        /// Which list: `b`, `e` or `I`.
        mode: char,
        /// What is on it.
        masks: Vec<ListedMask>,
    },
    /// The answer to [`Command::ListChannels`], once it is complete.
    ChannelsListed {
        /// The channels.
        channels: Vec<ListedChannel>,
    },
    /// The list asked for with [`Command::ListChannels`] will not come. This is the only event for
    /// it, also when the server said no.
    ChannelListFailed {
        /// Why.
        reason: SendFailure,
    },
    /// The message of the day, once it is complete. A server sends it when we connect.
    MessageOfTheDay {
        /// Its lines, or nothing when the server has none.
        text: Option<String>,
    },
    /// Every invitation link we have made. It comes for [`Command::ListInviteLinks`], and again
    /// after we make or delete one.
    InviteLinks {
        /// The links, in the order of the server.
        links: Vec<Invitation>,
    },
    /// The channel modes this server has, by name. It comes while we connect, and again when they
    /// change.
    NamedModesOffered {
        /// The modes.
        modes: Vec<NamedMode>,
    },
    /// Someone was invited to a channel: we were, or a channel we run tells us about it.
    Invited {
        /// The channel.
        channel: String,
        /// Who is invited.
        nick: String,
        /// Who invited them.
        by: String,
        /// Their username, when the server says.
        username: Option<String>,
        /// Their host, when the server says.
        host: Option<String>,
    },
    /// We did not send a command that has no id. One with an id ends in the event it always ends in.
    CommandRefused {
        /// The `type` of the [`Command`], such as `redact_message`, or `bouncer_network` for that
        /// part of the settings.
        command: String,
        /// Why.
        reason: Refusal,
    },
    /// A line we were about to send held a CR, LF or NUL, or no command, so we did not send it.
    LineRefused {
        /// The IRC command it started with. The rest may hold a secret.
        command: String,
    },
    /// A line arrived that the engine has no dedicated handling for yet. Everything is surfaced, so
    /// a host is never blind to traffic the engine does not model.
    RawLine {
        /// The parsed line.
        message: RawMessage,
    },
    /// Someone sent a bodiless message whose tags the engine does not know, for a host that does.
    TagMessage {
        /// The channel or conversation it was sent in.
        target: String,
        /// Who sent it.
        sender: String,
        /// The tags it carried, bounded in number and size.
        tags: alloc::collections::BTreeMap<String, String>,
        /// True when it arrived inside history rather than live.
        historical: bool,
    },
    /// The host fell too far behind, so we dropped events from here on: changes of the model,
    /// typing, presence, tokens, raw lines and tag messages. Everything else still arrived.
    ///
    /// The host has to read its chats again. Where the oldest message we hold is newer than the
    /// newest one the host has, it may miss some in between.
    EventsLost {
        /// How many.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        count: u64,
    },
}

/// One connection to one server, over any number of links.
///
/// It remembers the channels, their keys and the account from one link to the next, so a host makes
/// a new client for every other server.
pub struct Client {
    config: Config,
    phase: ConnectionPhase,
    caps: Capabilities,
    isupport: Isupport,
    model: Model,
    batches: Batches,
    monitor: WatchList,
    /// Channel keys, so a rejoin after a reconnect is not refused for want of one.
    channel_keys: alloc::collections::BTreeMap<obby_proto::CaseFolded, Secret>,
    history: History,
    pending_joins: PendingJoins,
    catching_up: CatchingUp,
    listings: Listings,
    named_modes: NamedModes,
    /// Joins the host asked for before the server let us in.
    held_joins: Vec<(String, Option<Secret>)>,
    /// What we asked the server to say while we are away.
    away: Option<String>,
    /// Metadata keys we subscribed to, so a reconnect can ask again.
    metadata_subscriptions: Vec<String>,
    #[cfg(feature = "voice")]
    calls: crate::call::Calls,
    #[cfg(feature = "obby")]
    commands: crate::extensions::Commands,
    #[cfg(feature = "obby")]
    bots: crate::extensions::Bots,
    timers: Timers,
    /// How many labels we made.
    labels: u64,
    sending: Sending,
    pacer: Pacer,
    markers: Markers,
    link: Link,
    monotonic_ms: u64,
    wall_clock: WallClock,
    /// True while we are skipping the remainder of a line that grew past what we will hold.
    discarding: bool,
    dropped_lines: u64,
    login: Login,
    account: AccountRequests,
    /// The attributes of each network of the bouncer, by its id.
    bouncer_networks: BTreeMap<String, BTreeMap<String, String>>,
    persistence: Option<PersistenceStatus>,
    #[cfg(feature = "obby")]
    services: Services,
    /// The services whose token we asked for and did not get yet, oldest first.
    #[cfg(feature = "obby")]
    tokens_asked: Vec<String>,
    random: Option<Random>,
    /// How many nicks the server refused on this connection.
    nick_refusals: usize,
    /// True while our own try for the wanted nick has no answer.
    asked_nick_back: bool,
    /// Bytes read from the transport that do not yet form a whole line.
    partial: Vec<u8>,
    outbox: VecDeque<Vec<u8>>,
    events: Events,
    #[cfg(feature = "e2ee")]
    chats: crate::e2ee::Chats,
    /// The raw lines we encrypted that the server has not echoed yet, or without `echo-message` the
    /// ones the host has not written yet.
    #[cfg(feature = "e2ee")]
    awaited: VecDeque<encryption::Sealed>,
    /// The row a push left of each long message that is arriving on this connection, by its chat and
    /// what its lines have in common.
    #[cfg(feature = "e2ee")]
    pushed_parts: BTreeMap<(obby_proto::CaseFolded, String), String>,
    /// What encryption had to do with the line being folded.
    #[cfg(feature = "e2ee")]
    reading: Option<crate::model::MessageEncryption>,
}

impl core::fmt::Debug for Client {
    /// The queues hold passwords, tokens and channel keys, so we print only what names no secret.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.config)
            .field("phase", &self.phase)
            .field("nick", &self.nick())
            .field("caps", &self.caps)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Build an engine that has not connected yet. Nothing is written until [`Client::handle_connected`].
    ///
    /// ```
    /// use obby_client::{Client, Config, ConnectionPhase};
    ///
    /// let mut client = Client::new(Config::new("mynick"));
    /// assert_eq!(client.nick(), "mynick");
    /// assert_eq!(client.phase(), ConnectionPhase::Disconnected);
    /// assert!(client.poll_transmit().is_none());
    /// ```
    pub fn new(config: Config) -> Self {
        let config = config.with_defaults();
        let mut model = Model::with_retention(config.retention);
        model.me.nick.clone_from(&config.nick);
        Self {
            model,
            wall_clock: WallClock::default(),
            discarding: false,
            dropped_lines: 0,
            config,
            phase: ConnectionPhase::Disconnected,
            caps: Capabilities::default(),
            isupport: Isupport::default(),
            batches: Batches::default(),
            monitor: WatchList::default(),
            channel_keys: alloc::collections::BTreeMap::new(),
            history: History::default(),
            pending_joins: PendingJoins::default(),
            catching_up: CatchingUp::default(),
            listings: Listings::default(),
            named_modes: NamedModes::default(),
            metadata_subscriptions: Vec::new(),
            #[cfg(feature = "voice")]
            calls: crate::call::Calls::default(),
            #[cfg(feature = "obby")]
            commands: crate::extensions::Commands::default(),
            #[cfg(feature = "obby")]
            bots: crate::extensions::Bots::default(),
            timers: Timers::new(),
            labels: 0,
            sending: Sending::default(),
            pacer: Pacer::default(),
            markers: Markers::default(),
            link: Link::default(),
            monotonic_ms: 0,
            login: Login::default(),
            account: AccountRequests::default(),
            bouncer_networks: BTreeMap::new(),
            persistence: None,
            #[cfg(feature = "obby")]
            services: Services::default(),
            #[cfg(feature = "obby")]
            tokens_asked: Vec::new(),
            random: None,
            held_joins: Vec::new(),
            away: None,
            nick_refusals: 0,
            asked_nick_back: false,
            partial: Vec::new(),
            outbox: VecDeque::new(),
            events: Events::default(),
            #[cfg(feature = "e2ee")]
            chats: crate::e2ee::Chats::new(),
            #[cfg(feature = "e2ee")]
            awaited: VecDeque::new(),
            #[cfg(feature = "e2ee")]
            pushed_parts: BTreeMap::new(),
            #[cfg(feature = "e2ee")]
            reading: None,
        }
    }

    /// Do whatever has fallen due. Call it when [`Client::poll_timeout`] says so.
    ///
    /// After the machine slept, read what the socket holds first, or call [`Client::check_link`], so
    /// a link that lives is not taken for dead.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now};
    /// let mut client = Client::new(Config::new("mynick"));
    /// let connected_at = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_740_000,
    /// };
    /// client.handle_connected(true, connected_at);
    /// while client.poll_transmit().is_some() {}
    ///
    /// // sleeping until exactly the next deadline is all a host's loop has to do
    /// let due_ms = client.poll_timeout().expect("the keepalive is armed by now");
    /// client.tick(Now {
    ///     monotonic_ms: due_ms,
    ///     unix_ms: 1_788_688_800_000,
    /// });
    /// assert_eq!(client.poll_transmit(), Some(b"PING mynick\r\n".to_vec()));
    /// ```
    pub fn tick(&mut self, now: Now) {
        self.set_clocks(now);

        for deadline in self.timers.expire(now) {
            match deadline {
                Deadline::PingKeepalive => self.ping(DEAD_LINK_MS),
                Deadline::DeadLink => self.events.push_back(Event::LinkDead),
                Deadline::Login => self.login_timed_out(),
                Deadline::Enter if self.catching_up == CatchingUp::Entering => self.join_channels(),
                Deadline::Enter => {}
                Deadline::ChannelList => self.end_channel_list(SendFailure::Unanswered),
                Deadline::SteadyLink => self.link.backoff.reset(),
                Deadline::ReclaimNick => self.reclaim_nick(),
                Deadline::Typing(target, who) => self.expire_typing(&target, &who),
                #[cfg(feature = "voice")]
                Deadline::Call => self.tick_call(),
            }
        }

        for channel in self.pending_joins.expire(now.monotonic_ms) {
            self.rejoin(&[channel]);
        }
        #[cfg(feature = "e2ee")]
        self.encryption_tick();
        self.chase_sends();
        self.expire_history();
        self.release_paced();
        self.chase_catch_up();
    }

    /// When [`Client::tick`] next has something to do, as a monotonic instant.
    ///
    /// A host sleeps until exactly then, or until it has something else to tell the engine. A moment
    /// that has passed is due now.
    pub fn poll_timeout(&self) -> Option<u64> {
        [
            self.timers.next(),
            self.pending_joins.next_deadline(),
            self.sending.next_deadline(),
            self.history.next_deadline(),
            self.paced_at(),
            #[cfg(feature = "e2ee")]
            self.chats.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn is_member(&self, channel: &obby_proto::CaseFolded) -> bool {
        self.model
            .channel(channel)
            .is_some_and(|channel| channel.members.contains_key(&self.our_key()))
    }

    /// A label no other line has, when the server repeats labels in its replies.
    fn next_label(&mut self) -> Option<String> {
        if !self.caps.has("labeled-response") {
            return None;
        }
        self.labels += 1;
        Some(alloc::format!("l{}", self.labels))
    }

    /// Feed whatever the transport read. Partial lines are held until the rest arrives.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now};
    /// let mut client = Client::new(Config::new("mynick"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    ///
    /// client.handle_connected(true, now);
    /// while client.poll_transmit().is_some() {}
    ///
    /// // a socket read splits wherever it likes, and the engine holds the remainder
    /// client.handle_bytes(b"PING :ab", now);
    /// assert!(client.poll_transmit().is_none());
    ///
    /// client.handle_bytes(b"c\r\n", now);
    /// assert_eq!(client.poll_transmit(), Some(b"PONG abc\r\n".to_vec()));
    /// ```
    pub fn handle_bytes(&mut self, data: &[u8], now: Now) {
        self.set_clocks(now);
        if self.link.halted {
            return;
        }
        // a server that paces our commands answers a PING late, so we take any bytes it sends, even
        // a line we go on to drop, as proof the link is alive
        if !data.is_empty() {
            self.arm_keepalive();
        }
        let mut received = core::mem::take(&mut self.partial);
        received.extend_from_slice(data);
        // we end a line at any CR or LF, so no parameter we parse carries one into a line we send
        let mut lines = received.split(|byte| matches!(byte, b'\r' | b'\n'));
        let unfinished = lines.next_back().unwrap_or_default();
        for line in lines {
            if core::mem::take(&mut self.discarding) || line.is_empty() {
                continue;
            }
            // servers are not reliably UTF-8, and one bad byte must not cost us the line
            let text = String::from_utf8_lossy(line);
            if let Ok(message) = RawMessage::parse(&text) {
                self.handle_message(message);
            } else {
                self.dropped_lines = self.dropped_lines.saturating_add(1);
            }
        }
        if unfinished.len() > MAX_INBOUND_LINE {
            self.discarding = true;
            self.dropped_lines = self.dropped_lines.saturating_add(1);
        } else {
            self.partial = unfinished.to_vec();
        }
        self.release_paced();
        self.chase_catch_up();
    }

    /// How many inbound lines were dropped, either unparseable or more than we will hold.
    ///
    /// Nothing is returned to the host when a line is dropped, because there is nothing it could do
    /// about it. The count is here so a host can see that it is happening at all.
    pub fn dropped_lines(&self) -> u64 {
        self.dropped_lines
    }

    /// Bytes the host should write to the transport, or `None` when there are none.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now};
    /// let mut client = Client::new(Config::new("mynick"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.handle_connected(true, now);
    ///
    /// let mut socket = Vec::new();
    /// while let Some(bytes) = client.poll_transmit() {
    ///     socket.extend_from_slice(&bytes); // a real host writes these to its socket
    /// }
    /// assert!(socket.starts_with(b"CAP LS 302\r\n"));
    /// ```
    pub fn poll_transmit(&mut self) -> Option<Vec<u8>> {
        let bytes = self.outbox.pop_front();
        #[cfg(feature = "e2ee")]
        if let Some(line) = &bytes {
            self.show_unechoed(line);
        }
        bytes
    }

    /// The next thing that happened, or `None` when the host is caught up.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Event, Now};
    /// let mut client = Client::new(Config::new("mynick"));
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.handle_bytes(b":irc.example.org 001 mynick :Welcome\r\n", now);
    ///
    /// let mut registered_as = None;
    /// while let Some(event) = client.poll_event() {
    ///     if let Event::Registered { nick } = event {
    ///         registered_as = Some(nick);
    ///     }
    /// }
    /// assert_eq!(registered_as.as_deref(), Some("mynick"));
    /// ```
    pub fn poll_event(&mut self) -> Option<Event> {
        let event = self.events.pop_front();
        // each event has every key, so we make one when the host has read all the others
        #[cfg(feature = "e2ee")]
        let event = event.or_else(|| {
            let saved = self.chats.take_changed_keys()?;
            Some(Event::KeysChanged { saved })
        });
        event
    }

    /// Write a line, or queue it until the server has room. False when it cannot go. Text for
    /// somebody whose chat is encrypted goes out encrypted or is refused.
    fn send_line(&mut self, message: &RawMessage) -> bool {
        #[cfg(feature = "e2ee")]
        if let Some(is_out) = self.send_privately(message) {
            return is_out;
        }
        if message.is("PART") {
            self.note_leaving(message);
        }
        if let Some(lane) = self.lane_of(message) {
            self.pacer.queue(lane, message.clone().into());
            return true;
        }
        self.write_counted(message, false)
    }

    /// Where a line has to wait before it goes out, or nothing for one that goes now.
    fn lane_of(&self, message: &RawMessage) -> Option<Lane> {
        // the host closes the connection right after a QUIT
        if self.phase != ConnectionPhase::Registered || message.is("QUIT") {
            return None;
        }
        // we leave a channel behind what we said there, and come back behind that
        let moves_us = message.is("PART") || message.is("JOIN");
        if moves_us && self.has_more_to_say(message.param(0).unwrap_or_default()) {
            return Some(Lane::Send);
        }
        (!self.takes_command()).then_some(Lane::Command)
    }

    /// Ask the server for something nobody asked us for, once however often it gives us a reason.
    fn ask_for_ourselves(&mut self, line: RawMessage) {
        self.pacer.queue_once(Lane::Own, line);
        self.release_paced();
    }

    fn takes_command(&self) -> bool {
        let unanswered = self.sending.unanswered_bytes();
        self.pacer.takes_command(unanswered, self.monotonic_ms)
    }

    /// Write a line and count it against what the server takes.
    fn write_counted(&mut self, message: &RawMessage, is_answered: bool) -> bool {
        let is_out = self.write_line(message);
        if is_out {
            let bytes = self.outbox.back().map_or(0, Vec::len);
            self.pacer
                .spend(message, bytes, is_answered, self.monotonic_ms);
            if message.is("WHOIS") {
                let who = message.trailing().unwrap_or_default();
                self.sending.note_whois(&self.isupport.fold(who));
            }
        }
        is_out
    }

    fn write_line(&mut self, message: &RawMessage) -> bool {
        if self.phase == ConnectionPhase::Disconnected {
            return false;
        }
        let line = alloc::format!("{message}");
        if line.contains(['\r', '\n', '\0']) || RawMessage::parse(&line).is_err() {
            let command = message.command.chars();
            self.events.push_back(Event::LineRefused {
                command: command.take_while(char::is_ascii_alphanumeric).collect(),
            });
            return false;
        }
        let mut line = line.into_bytes();
        line.extend_from_slice(b"\r\n");
        self.outbox.push_back(line);
        true
    }

    /// How far registration has got.
    pub fn phase(&self) -> ConnectionPhase {
        self.phase
    }

    /// The nick the server currently knows us by.
    pub fn nick(&self) -> &str {
        &self.model.me.nick
    }

    /// The capabilities the server offers and the ones we hold.
    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Everything the server advertised about itself: casemapping, prefixes, mode classes, limits.
    pub fn isupport(&self) -> &Isupport {
        &self.isupport
    }

    /// Everything the connection knows: channels, members, conversations, messages.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The casemapping to fold nicks and channel names with, from ISUPPORT.
    pub fn casemapping(&self) -> Casemapping {
        self.isupport.casemapping()
    }

    fn handle_message(&mut self, message: RawMessage) {
        if self.link.halted {
            return;
        }
        if message.is("BATCH") {
            self.handle_batch(&message);
            return;
        }
        // a line inside an open batch is held until the batch closes, so history arrives as one
        // consistent block rather than trickling in and reordering what is already shown
        if let Some(message) = self.batches.route(message) {
            self.dispatch(&message);
        }
    }

    /// Act on one line that is happening now.
    fn dispatch(&mut self, message: &RawMessage) {
        self.act_on(message);
        self.note_reply(message);
        // a reply of several lines settles when its batch closes
        let label = message.tag("label");
        if let Some(label) = label.filter(|_| !message.tags.contains("batch")) {
            self.settle_command(label);
        }
    }

    fn act_on(&mut self, message: &RawMessage) {
        if let Some(nick) = message.param(1).filter(|_| message.is("401")) {
            self.forget_gone(&self.isupport.fold(nick));
        }
        // what a label answers is the command that has it, and our JOIN and WHOIS have none
        let is_labelled = message.tag("label").is_some();
        let is_taken =
            !is_labelled && (self.handle_absent(message) || self.handle_refused_join(message));
        if self.settle_refused(message, is_taken)
            || is_taken
            || self.settle_refused_history(message)
        {
            return;
        }
        if message.is("305") || message.is("306") {
            self.handle_own_away(message);
            return;
        }
        if message.is("PONG") {
            self.settle_pong(message.trailing().unwrap_or_default());
            return;
        }
        if message.is("ACK") {
            if let Some(label) = message.tag("label") {
                self.settle_empty_history(label);
                self.settle_label(label);
            }
            return;
        }
        if message.is("PING") {
            let token = message.trailing().unwrap_or_default().to_string();
            self.write_line(&RawMessage::new("PONG", [token]));
            return;
        }
        if message.is("CAP") {
            self.handle_cap(message);
            return;
        }
        if message.is("001") {
            self.handle_welcome(message);
            return;
        }
        if message.is("005") {
            self.handle_isupport(message);
            return;
        }
        // the message of the day, or its absence, ends what a server says about itself
        if matches!(message.command.as_str(), "376" | "422") {
            self.link.casemapping_is_settled = true;
        }
        if message.is("TAGMSG") && self.handle_typing(message) {
            return;
        }
        #[cfg(feature = "voice")]
        if message.is("TAGMSG") && self.handle_rtc(message) {
            return;
        }
        #[cfg(feature = "obby")]
        if message.is("TAGMSG") && self.handle_bot_tags(message) {
            return;
        }
        #[cfg(feature = "obby")]
        if message.is("CMDSLIST") {
            self.commands.apply(message);
            // a long list takes several lines, and the host only has to read it once
            if self.events.back() != Some(&Event::AllowedCommandsChanged) {
                self.events.push_back(Event::AllowedCommandsChanged);
            }
            return;
        }
        if matches!(message.command.as_str(), "730" | "731") {
            self.handle_monitor(message);
            return;
        }
        if self.handle_offered_modes(message)
            || self.handle_named_modes(message)
            || self.handle_listing(message)
            || self.handle_invite(message)
            || self.handle_request_reply(message)
        {
            return;
        }
        if let Some(severity) = severity_of(&message.command)
            && self.handle_standard_reply(severity, message)
        {
            return;
        }
        if nick::NICK_REFUSALS.contains(&message.command.as_str()) {
            self.handle_nick_refused(message);
            return;
        }
        self.notice_free_nick(message);
        if self.handle_login_reply(message) {
            return;
        }
        if message.is("MARKREAD") {
            self.confirm_marker(message);
        }
        #[cfg(feature = "e2ee")]
        let Some(message) = &self.open_private(message, None) else {
            return;
        };
        self.fold_and_settle(message);
    }

    fn handle_isupport(&mut self, message: &RawMessage) {
        // params are `<nick> <token>... :are supported by this server`, so the first and last are
        // not tokens
        let tokens = message
            .params
            .iter()
            .skip(1)
            .take(message.params.len().saturating_sub(2));
        let before = self.isupport.casemapping();
        for token in tokens {
            let name = token.trim_start_matches('-').split(['=', '+']).next();
            if name == Some("CASEMAPPING")
                && self.phase == ConnectionPhase::Registered
                && core::mem::replace(&mut self.link.casemapping_is_settled, true)
            {
                continue;
            }
            let applied = self.isupport.apply(token);
            #[cfg(feature = "obby")]
            self.note_service_token(&applied.name, applied.value.as_deref());
            let name = applied.name.clone();
            self.events.replace(
                Event::IsupportToken {
                    token: applied.name,
                    value: applied.value,
                },
                |event| matches!(event, Event::IsupportToken { token, .. } if *token == name),
            );
        }
        self.name_modes();
        let casemapping = self.isupport.casemapping();
        if casemapping != before {
            // a host can restore its chats before the server says how it folds their names
            let keys: Vec<_> = self
                .model
                .channels()
                .filter_map(|(folded, channel)| {
                    let key = self.channel_keys.get(folded)?;
                    Some((casemapping.fold(&channel.name), key.clone()))
                })
                .collect();
            self.channel_keys.extend(keys);
            self.monitor.refold(casemapping);
            let channels = self.model.channels().map(|(key, _)| key);
            let people = self.model.conversations().map(|(key, _)| key);
            for chat in channels.chain(people).cloned().collect::<Vec<_>>() {
                self.stop_typing(&chat);
            }
            for (from, to) in self.model.refold(casemapping) {
                let counts = session::counts(&mut self.context(None), &to);
                let merged = if self.isupport.is_channel(&to) {
                    ModelChange::ChannelRenamed { from, to }
                } else {
                    ModelChange::NickChanged { from, to }
                };
                for change in core::iter::once(merged).chain(counts) {
                    self.events.push_back(Event::ModelChanged { change });
                }
            }
            self.mark_ignored();
            #[cfg(feature = "obby")]
            {
                self.bots.refold(casemapping);
                self.show_bots();
            }
        }
    }
}

/// How serious a `standard-replies` message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum Severity {
    /// The command did not happen.
    Fail,
    /// The command happened, with a caveat.
    Warn,
    /// Something worth saying, with nothing gone wrong.
    Note,
}

/// The most we will buffer while assembling one inbound line.
///
/// A stream that never sends a newline, whether hostile or merely stuck, would otherwise grow the
/// buffer until the process dies. This is the largest line any server may legally send: the tag
/// budget plus the rest of the line.
const MAX_INBOUND_LINE: usize = obby_proto::MAX_TAG_BYTES + obby_proto::MAX_LINE_BYTES;

/// Read the severity off a `standard-replies` verb.
fn severity_of(command: &str) -> Option<Severity> {
    match command.to_ascii_uppercase().as_str() {
        "FAIL" => Some(Severity::Fail),
        "WARN" => Some(Severity::Warn),
        "NOTE" => Some(Severity::Note),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Command;

    fn drain(client: &mut Client) -> String {
        let mut out = String::new();
        while let Some(bytes) = client.poll_transmit() {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
        out
    }

    fn events(client: &mut Client) -> Vec<Event> {
        let mut out = Vec::new();
        while let Some(event) = client.poll_event() {
            out.push(event);
        }
        out
    }

    /// A client that wrote its first lines.
    fn connected() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);
        client
    }

    #[test]
    fn registration_starts_with_cap_ls_then_nick_and_user() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        assert_eq!(
            drain(&mut client),
            "CAP LS 302\r\nNICK me\r\nUSER me 0 * me\r\n"
        );
    }

    #[test]
    fn a_password_precedes_nick() {
        let mut config = Config::new("me");
        config.password = Some("hunter2".into());
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        let sent = drain(&mut client);
        let pass = sent.find("PASS").expect("pass is sent");
        let nick = sent.find("NICK").expect("nick is sent");
        assert!(pass < nick);
    }

    #[test]
    fn answers_ping_with_the_same_token() {
        let mut client = connected();
        client.handle_bytes(b"PING :abc123\r\n", client.clock());
        assert_eq!(drain(&mut client), "PONG abc123\r\n");
    }

    #[test]
    fn holds_a_partial_line_until_the_rest_arrives() {
        let mut client = connected();
        client.handle_bytes(b"PING :ab", client.clock());
        assert_eq!(drain(&mut client), "");
        client.handle_bytes(b"c\r\n", client.clock());
        assert_eq!(drain(&mut client), "PONG abc\r\n");
    }

    #[test]
    fn ends_a_line_at_a_lone_cr_or_lf() {
        let mut client = connected();
        client.handle_bytes(b"PING :a\rPING :b\nPING :c\r", client.clock());
        client.handle_bytes(b"\n", client.clock());
        assert_eq!(drain(&mut client), "PONG a\r\nPONG b\r\nPONG c\r\n");
        assert_eq!(client.dropped_lines(), 0, "an empty line is not a bad one");
    }

    #[test]
    fn refuses_to_send_a_line_with_a_break_or_nul() {
        let mut client = connected();
        client.send(
            Command::SendRawLine {
                line: "PRIVMSG #c :hi\nQUIT".into(),
            },
            client.clock(),
        );
        client.send(
            Command::Part {
                channel: "#c".into(),
                reason: Some("bye\0".to_string()),
            },
            client.clock(),
        );
        assert_eq!(drain(&mut client), "");
        assert_eq!(
            events(&mut client),
            [
                Event::LineRefused {
                    command: "PRIVMSG".to_string()
                },
                Event::LineRefused {
                    command: "PART".to_string()
                },
            ]
        );
    }

    #[test]
    fn escapes_every_outgoing_tag_value() {
        let mut client = connected();
        client.handle_bytes(
            b":s CAP * ACK :message-tags echo-message\r\n",
            client.clock(),
        );
        drain(&mut client);
        client.send(
            Command::AddReaction {
                target: "#c".into(),
                msgid: "m1".into(),
                emoji: "a b;c\\d\r\n".into(),
            },
            client.clock(),
        );
        assert_eq!(
            drain(&mut client),
            "@+draft/react=a\\sb\\:c\\\\d\\r\\n;+draft/reply=m1 TAGMSG #c\r\n"
        );
    }

    #[test]
    fn a_topic_is_one_line_whatever_was_typed() {
        let mut client = connected();
        client.send(
            Command::SetTopic {
                id: None,
                channel: "#c".into(),
                topic: Some("new\n\ntopic\r".to_string()),
            },
            client.clock(),
        );
        assert_eq!(drain(&mut client), "TOPIC #c :new topic\r\n");
    }

    #[test]
    fn a_refused_line_names_its_command_and_nothing_behind_it() {
        let mut client = connected();
        for line in ["PASS:hunter2\rx", "pass:hunter2\0", "PASS\u{a0}hunter2\0"] {
            client.send(Command::SendRawLine { line: line.into() }, client.clock());
        }
        let refused = |command: &str| Event::LineRefused {
            command: command.to_string(),
        };
        assert_eq!(
            events(&mut client),
            [refused("PASS"), refused("pass"), refused("PASS")]
        );
    }

    #[test]
    fn a_line_without_a_command_never_leaves() {
        let mut client = connected();
        let line = RawMessage::new("", ["PRIVMSG", "bob", "hi"]);
        assert!(
            !client.send_line(&line),
            "its target could pass for a command"
        );
        for line in ["", ":me", "@+typing=active"] {
            client.send(Command::SendRawLine { line: line.into() }, client.clock());
        }
        assert_eq!(drain(&mut client), "");
        let refused = Event::LineRefused {
            command: String::new(),
        };
        assert_eq!(events(&mut client), alloc::vec![refused; 4]);
    }

    #[test]
    fn survives_a_line_that_is_not_utf8() {
        let mut client = connected();
        client.handle_bytes(b"PING :\xff\xfe\r\n", client.clock());
        assert!(drain(&mut client).starts_with("PONG"));
    }

    #[test]
    fn does_not_end_negotiation_until_every_request_is_answered() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);

        client.handle_bytes(b":s CAP * LS :multi-prefix away-notify\r\n", client.clock());
        assert_eq!(
            drain(&mut client),
            "CAP REQ :multi-prefix away-notify\r\n",
            "a server slows down a client that sends a line for each name"
        );

        client.handle_bytes(b":s CAP * ACK :multi-prefix\r\n", client.clock());
        assert_eq!(client.phase(), ConnectionPhase::Negotiating);

        client.handle_bytes(b":s CAP * NAK :away-notify\r\n", client.clock());
        assert_eq!(client.phase(), ConnectionPhase::Registering);
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn one_refused_capability_takes_no_other_down_with_it() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.handle_bytes(b":s CAP * LS :multi-prefix away-notify\r\n", client.clock());
        drain(&mut client);

        client.handle_bytes(
            b":s CAP * NAK :multi-prefix away-notify never-asked\r\n",
            client.clock(),
        );
        assert_eq!(
            drain(&mut client),
            "CAP REQ multi-prefix\r\nCAP REQ away-notify\r\n"
        );
        client.handle_bytes(
            b":s CAP * NAK :multi-prefix\r\n:s CAP * ACK :away-notify\r\n",
            client.clock(),
        );
        assert!(client.capabilities().has("away-notify"));
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn a_long_request_is_cut_into_lines_a_server_can_repeat() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);
        let all = crate::WANTED_CAPS.join(" ");
        client.handle_bytes(
            alloc::format!(":s CAP * LS :{all}\r\n").as_bytes(),
            client.clock(),
        );

        let sent = drain(&mut client);
        let names: Vec<&str> = sent
            .lines()
            .filter_map(|line| line.strip_prefix("CAP REQ :"))
            .flat_map(str::split_whitespace)
            .collect();
        assert_eq!(names, crate::WANTED_CAPS);
        assert!(sent.lines().all(|line| line.len() < 350), "got: {sent}");
    }

    #[test]
    fn waits_for_the_last_line_of_a_multiline_cap_ls() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);

        client.handle_bytes(b":s CAP * LS * :multi-prefix\r\n", client.clock());
        assert_eq!(
            drain(&mut client),
            "",
            "a continuation must not trigger a request"
        );

        client.handle_bytes(b":s CAP * LS :away-notify\r\n", client.clock());
        let requested = drain(&mut client);
        assert!(requested.contains("multi-prefix"));
        assert!(requested.contains("away-notify"));
    }

    #[test]
    fn ends_negotiation_when_the_server_offers_nothing_we_want() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);
        client.handle_bytes(b":s CAP * LS :some-cap-we-do-not-know\r\n", client.clock());
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn cap_new_requests_a_late_capability() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        drain(&mut client);
        client.handle_bytes(b":s CAP * LS :\r\n", client.clock());
        drain(&mut client);
        client.handle_bytes(b":s CAP * NEW :away-notify\r\n", client.clock());
        assert!(drain(&mut client).contains("CAP REQ away-notify"));
    }

    #[test]
    fn takes_the_nick_the_server_gives_us() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me_ :Welcome\r\n", client.clock());
        assert_eq!(client.nick(), "me_");
        assert_eq!(client.phase(), ConnectionPhase::Registered);
        assert_eq!(
            events(&mut client),
            [Event::Registered {
                nick: "me_".to_string()
            }]
        );
    }

    #[test]
    fn reads_the_casemapping_from_isupport() {
        let mut client = Client::new(Config::new("me"));
        assert_eq!(client.casemapping(), Casemapping::Rfc1459);
        client.handle_bytes(
            b":s 005 me CASEMAPPING=ascii CHANTYPES=#^$ PREFIX=(qaohv)~&@%+ :are supported\r\n",
            client.clock(),
        );
        assert_eq!(client.casemapping(), Casemapping::Ascii);
        assert!(
            client.isupport().is_channel("^voice"),
            "obby voice channels arrive through CHANTYPES like any other"
        );
        assert_eq!(client.isupport().prefix().mode_for_char('%'), Some('h'));
        assert_eq!(
            events(&mut client)
                .into_iter()
                .filter_map(|event| match event {
                    Event::IsupportToken { token, value } => Some((token, value)),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [
                ("CASEMAPPING".to_string(), Some("ascii".to_string())),
                ("CHANTYPES".to_string(), Some("#^$".to_string())),
                ("PREFIX".to_string(), Some("(qaohv)~&@%+".to_string())),
            ]
        );
    }

    #[test]
    fn a_negated_isupport_token_restores_the_default() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(
            b":s 005 me CASEMAPPING=ascii :are supported\r\n",
            client.clock(),
        );
        assert_eq!(client.casemapping(), Casemapping::Ascii);
        client.handle_bytes(b":s 005 me -CASEMAPPING :are supported\r\n", client.clock());
        assert_eq!(client.casemapping(), Casemapping::Rfc1459);
    }

    #[test]
    fn walks_the_fallback_nicks_then_appends_underscores() {
        let mut config = Config::new("me");
        config.alt_nicks = alloc::vec!["me2".to_string(), "me3".to_string()];
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        drain(&mut client);

        client.handle_bytes(
            b":s 433 * me :Nickname is already in use\r\n",
            client.clock(),
        );
        assert_eq!(drain(&mut client), "NICK me2\r\n");
        client.handle_bytes(
            b":s 433 * me2 :Nickname is already in use\r\n",
            client.clock(),
        );
        assert_eq!(drain(&mut client), "NICK me3\r\n");
        client.handle_bytes(
            b":s 433 * me3 :Nickname is already in use\r\n",
            client.clock(),
        );
        assert_eq!(drain(&mut client), "NICK me_\r\n", "the list is exhausted");
        assert_eq!(client.nick(), "me_");
    }

    #[test]
    fn a_rename_refused_after_registration_is_the_hosts_problem() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        events(&mut client);
        drain(&mut client);
        client.handle_bytes(
            b":s 433 me taken :Nickname is already in use\r\n",
            client.clock(),
        );
        assert_eq!(
            drain(&mut client),
            "",
            "the engine did not ask for this rename"
        );
        assert!(matches!(client.poll_event(), Some(Event::RawLine { .. })));
    }

    #[test]
    fn surfaces_a_line_it_does_not_model() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 251 me :There are 3 users\r\n", client.clock());
        let Some(Event::RawLine { message }) = client.poll_event() else {
            panic!("an unmodelled line must still reach the host");
        };
        assert!(message.is("251"));
    }

    #[test]
    fn a_message_reaches_the_model_through_the_whole_path() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        client.handle_bytes(
            b"@msgid=x1 :bob!u@h PRIVMSG #obby :hello\r\n",
            client.clock(),
        );

        let folded = client.isupport().fold("#obby");
        let channel = client.model().channel(&folded).expect("we joined it");
        assert_eq!(channel.log.len(), 1);
        assert_eq!(
            channel.log.get("x1").map(|m| m.text.as_str()),
            Some("hello")
        );
        assert!(events(&mut client).iter().any(|event| matches!(
            event,
            Event::ModelChanged {
                change: ModelChange::MessageAdded { .. }
            }
        )));
    }

    #[test]
    fn registering_tells_the_model_who_we_are() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me_ :Welcome\r\n", client.clock());
        assert_eq!(
            client.model().me.nick,
            "me_",
            "the model has to agree with the connection about our own nick, or every own-message check is wrong"
        );
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;

    fn registered() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        while client.poll_event().is_some() {}
        client
    }

    fn texts(client: &Client) -> Vec<String> {
        let folded = client.isupport().fold("#obby");
        client
            .model()
            .channel(&folded)
            .expect("channel")
            .log
            .iter()
            .map(|m| m.text.clone())
            .collect()
    }

    #[test]
    fn a_multiline_message_arrives_as_one_message() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=m :bob!u@h PRIVMSG #obby :first line\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b"@batch=m :bob!u@h PRIVMSG #obby :second line\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH -m\r\n", client.clock());

        assert_eq!(
            texts(&client),
            vec!["first line\nsecond line".to_string()],
            "a paragraph the server split must not reach the host as several messages"
        );
    }

    #[test]
    fn a_concat_tagged_line_continues_the_one_before_it() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=m :bob!u@h PRIVMSG #obby :one long \r\n",
            client.clock(),
        );
        client.handle_bytes(
            b"@batch=m;draft/multiline-concat :bob!u@h PRIVMSG #obby :sentence\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH -m\r\n", client.clock());

        assert_eq!(texts(&client), vec!["one long sentence".to_string()]);
    }

    #[test]
    fn a_line_of_another_kind_inside_a_multiline_batch_stays_its_own_message() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=m :bob!u@h PRIVMSG #obby :spoken\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b"@batch=m :bob!u@h NOTICE #obby :noticed\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH -m\r\n", client.clock());

        assert_eq!(
            texts(&client),
            vec!["spoken".to_string(), "noticed".to_string()]
        );
    }

    #[test]
    fn a_batched_line_is_held_until_the_batch_closes() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +h chathistory #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=h;msgid=1 :bob!u@h PRIVMSG #obby :held\r\n",
            client.clock(),
        );
        assert!(
            texts(&client).is_empty(),
            "history must land as one block, not trickle in"
        );

        client.handle_bytes(b":s BATCH -h\r\n", client.clock());
        assert_eq!(texts(&client), ["held"]);
    }

    #[test]
    fn lines_that_share_an_id_in_a_batch_all_count() {
        let mut client = registered();
        for line in [
            ":s BATCH +i draft/isupport",
            "@batch=i;msgid=1 :s 005 me NETWORK=obby :are supported",
            "@batch=i;msgid=1 :s 005 me WHOX MONITOR=100 :are supported",
            ":s BATCH -i",
        ] {
            client.handle_bytes(alloc::format!("{line}\r\n").as_bytes(), client.clock());
        }
        assert!(client.isupport().has("NETWORK") && client.isupport().has("WHOX"));
        assert_eq!(client.isupport().number("MONITOR"), Some(100));
    }

    #[test]
    fn history_is_marked_as_replayed_and_live_traffic_is_not() {
        let mut client = registered();
        client.handle_bytes(
            b"@msgid=live :bob!u@h PRIVMSG #obby :now\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH +h chathistory #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=h;msgid=old :bob!u@h PRIVMSG #obby :before\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH -h\r\n", client.clock());

        let folded = client.isupport().fold("#obby");
        let channel = client.model().channel(&folded).expect("channel");
        assert_eq!(channel.log.get("live").map(|m| m.historical), Some(false));
        assert_eq!(channel.log.get("old").map(|m| m.historical), Some(true));
    }

    #[test]
    fn a_batch_nested_inside_history_is_still_history() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +outer chathistory #obby\r\n", client.clock());
        client.handle_bytes(
            b"@batch=outer :s BATCH +inner netsplit a.net b.net\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b"@batch=inner;msgid=n1 :bob!u@h PRIVMSG #obby :inside\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s BATCH -inner\r\n", client.clock());
        client.handle_bytes(b":s BATCH -outer\r\n", client.clock());

        let folded = client.isupport().fold("#obby");
        let channel = client.model().channel(&folded).expect("channel");
        assert_eq!(
            channel.log.get("n1").map(|m| m.historical),
            Some(true),
            "the ancestor chain decides, not the innermost batch type"
        );
    }

    #[test]
    fn a_line_tagged_for_an_unknown_batch_is_still_delivered() {
        let mut client = registered();
        client.handle_bytes(
            b"@batch=never-opened;msgid=x :bob!u@h PRIVMSG #obby :orphan\r\n",
            client.clock(),
        );
        assert_eq!(
            texts(&client),
            ["orphan"],
            "dropping it would lose a message whenever we miss a BATCH open"
        );
    }

    #[test]
    fn history_replayed_twice_is_stored_once() {
        let mut client = registered();
        for _ in 0..2 {
            client.handle_bytes(b":s BATCH +h chathistory #obby\r\n", client.clock());
            client.handle_bytes(
                b"@batch=h;msgid=dup :bob!u@h PRIVMSG #obby :again\r\n",
                client.clock(),
            );
            client.handle_bytes(b":s BATCH -h\r\n", client.clock());
        }
        assert_eq!(texts(&client), ["again"]);
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;
    use crate::timer::PING_KEEPALIVE_MS;

    fn at(ms: u64) -> Now {
        Now {
            monotonic_ms: ms,
            unix_ms: 1_700_000_000_000 + ms,
        }
    }

    fn sent(client: &mut Client) -> String {
        let mut out = String::new();
        while let Some(bytes) = client.poll_transmit() {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
        out
    }

    fn events(client: &mut Client) -> Vec<Event> {
        let mut out = Vec::new();
        while let Some(event) = client.poll_event() {
            out.push(event);
        }
        out
    }

    fn connected() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.tick(at(0));
        sent(&mut client);
        client
    }

    #[test]
    fn a_quiet_link_gets_a_keepalive_ping() {
        let mut client = connected();

        client.tick(at(PING_KEEPALIVE_MS - 1));
        assert_eq!(sent(&mut client), "", "nothing is due yet");

        client.tick(at(PING_KEEPALIVE_MS));
        assert_eq!(sent(&mut client), "PING me\r\n");
    }

    #[test]
    fn a_ping_with_no_answer_declares_the_link_dead() {
        let mut client = connected();
        client.tick(at(PING_KEEPALIVE_MS));
        events(&mut client);

        client.tick(at(PING_KEEPALIVE_MS + DEAD_LINK_MS - 1));
        assert_eq!(events(&mut client), [] as [Event; 0]);

        client.tick(at(PING_KEEPALIVE_MS + DEAD_LINK_MS));
        assert_eq!(events(&mut client), [Event::LinkDead]);
    }

    #[test]
    fn any_traffic_at_all_proves_the_link_is_alive() {
        let mut client = connected();
        client.tick(at(PING_KEEPALIVE_MS));
        sent(&mut client);

        client.handle_bytes(b":s PONG me :me\r\n", client.clock());
        client.tick(at(PING_KEEPALIVE_MS + DEAD_LINK_MS));
        assert!(
            !events(&mut client).contains(&Event::LinkDead),
            "a pong clears the dead-link deadline"
        );
    }

    #[test]
    fn a_line_we_drop_still_proves_the_link_is_alive() {
        let mut client = connected();
        client.tick(at(PING_KEEPALIVE_MS));
        sent(&mut client);

        client.handle_bytes(b"@only-tags\r\n:half a line", client.clock());
        client.tick(at(PING_KEEPALIVE_MS + DEAD_LINK_MS));
        assert!(!events(&mut client).contains(&Event::LinkDead));
        assert_eq!(client.dropped_lines(), 1);
    }

    #[test]
    fn the_next_deadline_is_reported_so_a_host_can_sleep_exactly() {
        let client = Client::new(Config::new("me"));
        assert_eq!(
            client.poll_timeout(),
            None,
            "nothing is pending before connecting"
        );
        assert_eq!(connected().poll_timeout(), Some(PING_KEEPALIVE_MS));
    }

    #[test]
    fn a_dropped_link_keeps_the_model_and_backs_off() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        client.handle_bytes(
            b"@msgid=x :bob!u@h PRIVMSG #obby :hello\r\n",
            client.clock(),
        );
        events(&mut client);

        client.handle_disconnected();
        let folded = client.isupport().fold("#obby");
        assert!(
            client.model().channel(&folded).is_some(),
            "losing the link must not lose the scrollback"
        );

        let first = events(&mut client);
        assert!(matches!(first.as_slice(), [Event::ReconnectAfter { .. }]));
    }

    #[test]
    fn backing_off_doubles_while_the_link_stays_down() {
        let mut client = Client::new(Config::new("me"));
        let mut delays = Vec::new();
        for _ in 0..3 {
            client.handle_disconnected();
            for event in events(&mut client) {
                if let Event::ReconnectAfter { after_ms } = event {
                    delays.push(after_ms);
                }
            }
        }
        assert!(
            delays.windows(2).all(|pair| pair[1] > pair[0]),
            "each attempt waits longer than the last, got {delays:?}"
        );
    }
}

/// Regression tests for defects found in review. Each names the input that used to break it.
#[cfg(test)]
mod hostile_input_tests {
    use super::*;

    fn registered() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(
            b":s 005 me CHANTYPES=# STATUSMSG=@+ PREFIX=(ov)@+ :are supported\r\n",
            client.clock(),
        );
        while client.poll_event().is_some() {}
        client
    }

    #[test]
    fn a_stream_with_no_newline_does_not_grow_without_bound() {
        let mut client = Client::new(Config::new("me"));
        for _ in 0..32 {
            client.handle_bytes(&[b'A'; 8192], client.clock());
        }
        assert!(
            client.dropped_lines() > 0,
            "an oversized line has to be given up on, not accumulated"
        );

        client.handle_bytes(b"\r\n:s 001 me :Welcome\r\n", client.clock());
        assert_eq!(
            client.phase(),
            ConnectionPhase::Registered,
            "the connection keeps working once the oversized line is behind us"
        );
    }

    #[test]
    fn an_absurd_server_time_does_not_take_the_process_down() {
        let mut client = registered();
        client.handle_bytes(
            b"@time=99999999999999999-01-01T00:00:00.000Z :bob!u@h PRIVMSG me :hi\r\n",
            client.clock(),
        );
        let folded = client.isupport().fold("bob");
        assert_eq!(
            client.model().conversation(&folded).map(|q| q.log.len()),
            Some(1),
            "an unusable timestamp falls back to our own, it does not panic or lose the message"
        );
    }

    #[test]
    fn a_channel_we_never_joined_is_never_invented() {
        let mut client = registered();
        client.handle_bytes(b":bob!u@h JOIN #ghost\r\n", client.clock());
        client.handle_bytes(b":bob!u@h TOPIC #ghost :not ours\r\n", client.clock());
        client.handle_bytes(b":s 353 me = #ghost :@bob\r\n", client.clock());
        client.handle_bytes(b":s 332 me #ghost :still not ours\r\n", client.clock());
        client.handle_bytes(b":bob!u@h MODE #ghost +m\r\n", client.clock());
        assert_eq!(
            client.model().channels().count(),
            0,
            "a server naming channels we are not in would otherwise grow the model without limit"
        );
    }

    #[test]
    fn a_status_message_still_belongs_to_its_channel() {
        let mut client = registered();
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        client.handle_bytes(
            b"@msgid=s1 :bob!u@h PRIVMSG @#obby :ops only\r\n",
            client.clock(),
        );

        let channel = client.isupport().fold("#obby");
        assert_eq!(
            client.model().channel(&channel).map(|c| c.log.len()),
            Some(1),
            "a message to the operators of a channel is still a message in that channel"
        );
        assert!(
            client
                .model()
                .conversation(&client.isupport().fold("bob"))
                .is_none(),
            "it must not become a private conversation"
        );
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use crate::Command;
    use crate::command::TypingState;

    fn ready(caps: &[u8]) -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.handle_bytes(
            b":s CAP * LS :echo-message labeled-response\r\n",
            client.clock(),
        );
        client.handle_bytes(caps, client.clock());
        client.handle_bytes(b":s CAP * ACK :message-tags draft/message-redaction draft/metadata-2 draft/channel-rename obby.world/invitation draft/authtoken draft/chathistory draft/read-marker\r\n", client.clock());
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        while client.poll_event().is_some() {}
        while client.poll_transmit().is_some() {}
        client
    }

    fn sent(client: &mut Client) -> String {
        let mut out = String::new();
        while let Some(bytes) = client.poll_transmit() {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
        out
    }

    fn events(client: &mut Client) -> Vec<Event> {
        let mut out = Vec::new();
        while let Some(event) = client.poll_event() {
            out.push(event);
        }
        out
    }

    #[test]
    fn joining_and_parting_go_out_as_written() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::Join {
                channel: "#secret".to_string(),
                key: Some("hunter2".into()),
            },
            client.clock(),
        );
        client.send(
            Command::Part {
                channel: "#obby".to_string(),
                reason: Some("see you".to_string()),
            },
            client.clock(),
        );
        let sent = sent(&mut client);
        assert!(sent.contains("JOIN #secret hunter2"));
        assert!(
            sent.contains("PART #obby :see you"),
            "a reason with a space needs its marker"
        );
    }

    #[test]
    fn clearing_a_topic_is_distinguishable_from_asking_for_one() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::SetTopic {
                id: None,
                channel: "#obby".to_string(),
                topic: None,
            },
            client.clock(),
        );
        assert!(
            sent(&mut client).contains("TOPIC #obby :"),
            "an empty trailing parameter clears the topic; omitting it would only ask what it is"
        );
    }

    #[test]
    fn a_reaction_names_the_message_it_reacts_to() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::AddReaction {
                target: "#obby".to_string(),
                msgid: "m1".to_string(),
                emoji: "👍".to_string(),
            },
            client.clock(),
        );
        let sent = sent(&mut client);
        assert!(sent.contains("+draft/react=👍"));
        assert!(sent.contains("+draft/reply=m1"));
        assert!(sent.contains("TAGMSG #obby"));
    }

    #[test]
    fn typing_says_how_far_along_we_are() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::SetTyping {
                target: "#obby".to_string(),
                state: TypingState::Active,
            },
            client.clock(),
        );
        assert!(sent(&mut client).contains("+typing=active"));
    }

    #[test]
    fn an_invitation_to_the_network_still_carries_its_description() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::CreateInviteLink {
                channel: None,
                description: Some("for the team".to_string()),
            },
            client.clock(),
        );
        assert!(
            sent(&mut client).contains("INVITELINK CREATE * :for the team"),
            "the channel is positional, so the network needs the star the server itself uses"
        );

        client.send(
            Command::CreateInviteLink {
                channel: None,
                description: None,
            },
            client.clock(),
        );
        assert!(sent(&mut client).contains("INVITELINK CREATE\r\n"));

        client.send(
            Command::CreateInviteLink {
                channel: Some("#obby".to_string()),
                description: None,
            },
            client.clock(),
        );
        assert!(sent(&mut client).contains("INVITELINK CREATE #obby"));
    }

    #[test]
    fn the_rest_of_the_invitation_commands_travel_whole() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(Command::ListInviteLinks, client.clock());
        client.send(
            Command::DeleteInviteLink {
                share_id: "abc123".to_string(),
            },
            client.clock(),
        );
        client.send(
            Command::RedeemInviteCode {
                code: "abc123".to_string(),
            },
            client.clock(),
        );
        client.send(
            Command::Whois {
                nick: "bob".to_string(),
            },
            client.clock(),
        );
        client.send(
            Command::RenameChannel {
                channel: "#obby".to_string(),
                new_name: "#obby-world".to_string(),
                reason: Some("tidying up".to_string()),
            },
            client.clock(),
        );
        let sent = sent(&mut client);
        assert!(sent.contains("INVITELINK LIST"));
        assert!(sent.contains("INVITELINK DELETE abc123"));
        assert!(sent.contains("INVITECODE abc123"));
        assert!(sent.contains("WHOIS bob"));
        assert!(sent.contains("RENAME #obby #obby-world :tidying up"));
    }

    #[test]
    fn a_token_line_we_cannot_read_still_reaches_the_host_raw() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.handle_bytes(b":s TOKEN REVOKED filehost\r\n", client.clock());
        assert!(
            events(&mut client)
                .iter()
                .any(|event| matches!(event, Event::RawLine { .. }))
        );
    }

    #[test]
    fn a_raw_line_that_will_not_parse_is_not_sent() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.send(
            Command::SendRawLine {
                line: Secret::default(),
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "",
            "a malformed line must not reach the wire"
        );
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::Command;

    fn sent(client: &mut Client) -> String {
        let mut out = String::new();
        while let Some(bytes) = client.poll_transmit() {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
        out
    }

    /// A client that has been around: registered, in two channels, with history.
    fn established() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        client.handle_bytes(b":s CAP * LS :draft/chathistory\r\n", client.clock());
        client.handle_bytes(b":s CAP * ACK :draft/chathistory\r\n", client.clock());
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #other\r\n", client.clock());
        client.handle_bytes(b":bob!u@h JOIN #obby\r\n", client.clock());
        client.handle_bytes(
            b"@msgid=last :bob!u@h PRIVMSG #obby :before the drop\r\n",
            client.clock(),
        );
        while client.poll_event().is_some() {}
        sent(&mut client);
        client
    }

    #[test]
    fn a_reconnect_rejoins_every_channel() {
        let mut client = established();
        client.handle_disconnected();
        client.handle_connected(true, client.clock());
        sent(&mut client);

        client.handle_bytes(b":s CAP * LS :draft/chathistory\r\n", client.clock());
        client.handle_bytes(b":s CAP * ACK :draft/chathistory\r\n", client.clock());
        client.handle_bytes(
            b":s 001 me :Welcome back\r\n:s PONG s :obby-caught-up-0\r\n",
            client.clock(),
        );
        let replay = sent(&mut client);

        assert!(replay.contains("JOIN #obby,#other\r\n"), "{replay}");
    }

    #[test]
    fn a_reconnect_joins_each_channel_once() {
        let mut client = established();
        client.handle_disconnected();
        client.handle_connected(true, client.clock());
        client.handle_bytes(
            b":s CAP * LS :\r\n:s 001 me :Welcome back\r\n:s PONG s :obby-caught-up-0\r\n",
            client.clock(),
        );
        sent(&mut client);

        client.send(
            Command::Join {
                channel: "#OBBY".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#new".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#new".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "JOIN #new\r\n");

        client.handle_bytes(
            b":s 474 me #other :Cannot join channel (+b)\r\n",
            client.clock(),
        );
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        sent(&mut client);
        client.send(
            Command::Join {
                channel: "#other".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#obby".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(
            sent(&mut client),
            "JOIN #other\r\nJOIN #obby\r\n",
            "a refused or finished join no longer holds the next one back"
        );
    }

    #[test]
    fn a_join_stops_waiting_on_a_fail_a_link_or_its_deadline() {
        let mut client = established();
        for channel in ["#fail", "#linked", "#silent"] {
            client.send(
                Command::Join {
                    channel: channel.into(),
                    key: None,
                },
                client.clock(),
            );
        }
        client.handle_bytes(
            b":s FAIL JOIN CHANNEL_CLOSED #fail :closed\r\n",
            client.clock(),
        );
        client.handle_bytes(
            b":s 470 me #linked #overflow :Forwarding\r\n",
            client.clock(),
        );
        sent(&mut client);
        client.send(
            Command::Join {
                channel: "#fail".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#linked".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#silent".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "JOIN #fail\r\nJOIN #linked\r\n");

        client.tick(Now {
            monotonic_ms: crate::timer::ANSWER_TIMEOUT_MS,
            unix_ms: 0,
        });
        sent(&mut client);
        client.send(
            Command::Join {
                channel: "#silent".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "JOIN #silent\r\n");
    }

    #[test]
    fn a_join_for_a_channel_we_are_in_never_waits() {
        let mut client = established();
        client.handle_bytes(
            b":s 353 me = #obby :me bob\r\n:s 366 me #obby :End\r\n",
            client.clock(),
        );
        sent(&mut client);
        client.send(
            Command::Join {
                channel: "#obby".into(),
                key: None,
            },
            client.clock(),
        );
        client.send(
            Command::Join {
                channel: "#obby".into(),
                key: None,
            },
            client.clock(),
        );
        assert_eq!(sent(&mut client), "JOIN #obby\r\nJOIN #obby\r\n");
    }

    #[test]
    fn the_scrollback_survives_but_the_member_list_does_not() {
        let mut client = established();
        let folded = client.isupport().fold("#obby");
        assert_eq!(
            client.model().channel(&folded).map(|c| c.members.len()),
            Some(2)
        );

        client.handle_disconnected();

        let channel = client
            .model()
            .channel(&folded)
            .expect("the channel outlives the link");
        assert!(
            channel.log.iter().any(crate::model::ChatMessage::is_said),
            "the messages happened, so they stay"
        );
        assert!(
            channel.members.is_empty(),
            "who is in a channel is only knowable while connected, so a stale list is a lie"
        );
    }

    #[test]
    fn a_first_connection_replays_nothing() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true, client.clock());
        sent(&mut client);
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        assert_eq!(
            sent(&mut client),
            "PING obby-caught-up-1\r\n",
            "there is nothing to resume into, so we only ask when the server is done"
        );
    }

    #[test]
    fn capabilities_are_renegotiated_rather_than_assumed_to_survive() {
        let mut client = established();
        assert!(client.capabilities().has("draft/chathistory"));
        client.handle_disconnected();
        assert!(
            !client.capabilities().has("draft/chathistory"),
            "the new link is a new negotiation; assuming otherwise sends commands the server never agreed to"
        );
    }
}

#[cfg(test)]
mod standard_reply_tests {
    use super::*;

    fn first_reply(raw: &[u8]) -> Event {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(raw, client.clock());
        client.poll_event().expect("a reply reaches the host")
    }

    #[test]
    fn a_failure_carries_its_code_and_description() {
        assert_eq!(
            first_reply(b":s FAIL JOIN CHANNEL_FULL #obby :Channel is full\r\n"),
            Event::ServerReply {
                severity: Severity::Fail,
                command: "JOIN".to_string(),
                code: "CHANNEL_FULL".to_string(),
                context: alloc::vec!["#obby".to_string()],
                text: "Channel is full".to_string(),
            }
        );
    }

    #[test]
    fn a_reply_with_no_context_still_parses() {
        assert_eq!(
            first_reply(b":s WARN * ACCOUNT_REQUIRED :MessageLog in for more\r\n"),
            Event::ServerReply {
                severity: Severity::Warn,
                command: "*".to_string(),
                code: "ACCOUNT_REQUIRED".to_string(),
                context: Vec::new(),
                text: "MessageLog in for more".to_string(),
            }
        );
    }

    #[test]
    fn a_note_is_reported_without_being_treated_as_an_error() {
        let Event::ServerReply { severity, .. } = first_reply(b":s NOTE * HELLO :Welcome\r\n")
        else {
            panic!("a NOTE is a standard reply");
        };
        assert_eq!(severity, Severity::Note);
    }

    #[test]
    fn a_reply_missing_its_code_is_dropped_rather_than_half_reported() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s FAIL\r\n", client.clock());
        assert!(matches!(client.poll_event(), Some(Event::RawLine { .. })));
    }
}

#[cfg(test)]
mod typing_tests {
    use super::*;
    use crate::timer::TYPING_EXPIRY_MS;

    fn at(ms: u64) -> Now {
        Now {
            monotonic_ms: ms,
            unix_ms: 1_700_000_000_000 + ms,
        }
    }

    fn joined() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n", client.clock());
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        while client.poll_event().is_some() {}
        client
    }

    fn typing_in(client: &Client, channel: &str) -> usize {
        client
            .model()
            .channel(&client.isupport().fold(channel))
            .map_or(0, |c| c.typing.len())
    }

    #[test]
    fn a_typing_indicator_is_not_a_message() {
        let mut client = joined();
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n", client.clock());
        assert_eq!(
            client
                .model()
                .channel(&client.isupport().fold("#obby"))
                .map(|c| c.log.len()),
            Some(0),
            "showing it as a message would put an empty row in the conversation"
        );
        assert_eq!(typing_in(&client, "#obby"), 1);
    }

    #[test]
    fn typing_stops_when_they_say_so() {
        let mut client = joined();
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n", client.clock());
        client.handle_bytes(b"@+typing=done :bob!u@h TAGMSG #obby\r\n", client.clock());
        assert_eq!(typing_in(&client, "#obby"), 0);
    }

    #[test]
    fn typing_goes_stale_on_its_own() {
        let mut client = joined();
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n", client.clock());
        while client.poll_event().is_some() {}

        client.tick(at(TYPING_EXPIRY_MS - 1));
        assert_eq!(typing_in(&client, "#obby"), 1);

        client.tick(at(TYPING_EXPIRY_MS));
        assert_eq!(
            typing_in(&client, "#obby"),
            0,
            "the done that would clear it can be lost, so it must expire by itself"
        );
        assert!(
            client
                .poll_event()
                .is_some_and(|event| matches!(event, Event::TypingChanged { active: false, .. }))
        );
    }

    #[test]
    fn a_repeated_indicator_does_not_report_twice() {
        let mut client = joined();
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n", client.clock());
        while client.poll_event().is_some() {}
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n", client.clock());
        assert!(
            client.poll_event().is_none(),
            "the indicator repeats on a timer, and reporting each repeat makes it flicker"
        );
    }

    #[test]
    fn typing_at_us_belongs_to_the_conversation_with_the_sender() {
        let mut client = joined();
        client.handle_bytes(b":bob!u@h PRIVMSG me :hi\r\n", client.clock());
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG me\r\n", client.clock());
        assert_eq!(
            client
                .model()
                .conversation(&client.isupport().fold("bob"))
                .map(|q| q.typing.len()),
            Some(1),
            "a conversation named after ourselves would be nobody"
        );
    }
}

#[cfg(all(test, feature = "obby"))]
mod bot_tests {
    use super::*;

    fn joined() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(
            b":s 005 me CHANTYPES=# CASEMAPPING=ascii :are supported\r\n",
            client.clock(),
        );
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        while client.poll_event().is_some() {}
        client
    }

    /// One bodiless TAGMSG carrying a base64 JSON tag, with any extra tags in front of it.
    fn tagged(extra: &str, tag: &str, json: &str, from: &str) -> alloc::vec::Vec<u8> {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::STANDARD.encode(json);
        alloc::format!("@{extra}{tag}={payload} :{from} TAGMSG me\r\n").into_bytes()
    }

    fn names(bot: &crate::extensions::Bot) -> Vec<&str> {
        let commands = bot.commands.iter().flatten();
        commands.map(|command| command.name.as_str()).collect()
    }

    #[test]
    fn a_discovery_batch_fills_the_registry_without_filling_the_conversation() {
        let mut client = joined();
        client.handle_bytes(b":s BATCH +b obby.world/channel-bots\r\n", client.clock());
        client.handle_bytes(&tagged(
            "batch=b;",
            "obby.world/bot-info",
            r#"{"event":"add","bot_id":"b1","nick":"WeatherBot","from_config":false,"commands":[{"name":"forecast"},{"name":"identify"}]}"#,
            "s",
        ), client.clock());
        client.handle_bytes(b":s BATCH -b\r\n", client.clock());

        let bot = &client.bots.get("weatherbot").expect("the bot").bot;
        assert_eq!(bot.nick, "WeatherBot");
        assert_eq!(bot.id.as_deref(), Some("b1"));
        assert_eq!(
            names(bot),
            ["forecast"],
            "a bot that registered itself must not shadow a privileged name"
        );
        assert!(
            client
                .model()
                .conversation(&client.isupport().fold("s"))
                .is_none(),
            "an announcement is not a message"
        );
    }

    #[test]
    fn a_withdrawal_forgets_the_bot() {
        let mut client = joined();
        client.handle_bytes(
            &tagged(
                "",
                "obby.world/bot-info",
                r#"{"event":"add","nick":"weatherbot"}"#,
                "s",
            ),
            client.clock(),
        );
        client.handle_bytes(
            &tagged(
                "",
                "obby.world/bot-info",
                r#"{"event":"remove","nick":"weatherbot"}"#,
                "s",
            ),
            client.clock(),
        );
        assert_eq!(client.state().bots, []);
    }

    #[test]
    fn a_command_list_from_a_nick_we_were_never_told_about_is_refused() {
        let mut client = joined();
        client.handle_bytes(
            &tagged(
                "",
                "+draft/bot-cmds",
                r#"{"commands":[{"name":"forecast"}]}"#,
                "stranger!u@h",
            ),
            client.clock(),
        );
        assert!(
            client.state().bots.is_empty(),
            "anyone could otherwise put entries in the command menu"
        );
    }

    #[test]
    fn a_command_list_from_an_announced_bot_is_kept() {
        let mut client = joined();
        client.handle_bytes(
            &tagged(
                "",
                "obby.world/bot-info",
                r#"{"event":"add","nick":"weatherbot","from_config":true}"#,
                "s",
            ),
            client.clock(),
        );
        client.handle_bytes(
            &tagged(
                "",
                "+draft/bot-cmds",
                r#"{"prefix":"/","commands":[{"name":"identify"},{"name":"forecast"}]}"#,
                "WeatherBot!u@bot.obby.world",
            ),
            client.clock(),
        );
        let bot = &client.bots.get("weatherbot").expect("the bot").bot;
        assert_eq!(
            names(bot),
            ["forecast"],
            "a privileged name never goes to a bot"
        );
    }

    #[test]
    fn an_announcement_we_cannot_read_is_counted_rather_than_shown() {
        let mut client = joined();
        client.handle_bytes(
            b"@obby.world/bot-info=not-base64-$$$ :s TAGMSG me\r\n",
            client.clock(),
        );
        assert_eq!(client.state().bots, []);
        assert!(client.dropped_lines() > 0);
    }
}

#[cfg(all(test, feature = "serde"))]
mod config_tests {
    use super::*;

    #[test]
    fn a_host_only_has_to_supply_the_nick() {
        let config: Config =
            serde_json::from_str(r#"{"nick":"me"}"#).expect("a partial config should deserialise");
        assert_eq!(config.nick, "me");
        assert_eq!(config.retention, crate::model::DEFAULT_RETENTION);
        assert_eq!(config.alt_nicks, [] as [String; 0]);
        assert!(config.sasl.is_none());
    }

    #[test]
    fn a_blank_username_is_filled_in_from_the_nick() {
        let config: Config = serde_json::from_str(r#"{"nick":"me"}"#).expect("deserialise");
        let mut client = Client::new(config);
        client.handle_connected(true, client.clock());
        let mut sent = String::new();
        while let Some(bytes) = client.poll_transmit() {
            sent.push_str(&String::from_utf8_lossy(&bytes));
        }
        assert!(
            sent.contains("USER me 0 * me"),
            "registering with an empty username is refused outright by some servers, got: {sent}"
        );
    }
}

#[cfg(test)]
mod live_view_tests {
    use super::*;
    use crate::Command;

    #[test]
    fn a_renamed_channel_keeps_the_key_a_reconnect_needs() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.send(
            Command::Join {
                channel: "#obby".into(),
                key: Some("hunter2".into()),
            },
            client.clock(),
        );
        client.handle_bytes(b":me!u@h JOIN #obby\r\n", client.clock());
        while client.poll_transmit().is_some() {}

        client.handle_bytes(
            b":s RENAME #obby #obby-world :spring clean\r\n",
            client.clock(),
        );
        client.handle_disconnected();
        client.handle_connected(true, client.clock());
        // the rejoin rides on registration finishing, not on the socket coming up
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());

        let mut sent = alloc::string::String::new();
        while let Some(bytes) = client.poll_transmit() {
            sent.push_str(&alloc::string::String::from_utf8_lossy(&bytes));
        }
        assert!(
            sent.contains("JOIN #obby-world hunter2"),
            "a rejoin without the key is refused by the server, and the key is filed under the \
             name the channel had: {sent}"
        );
    }

    #[test]
    fn a_dead_link_forgets_what_only_held_while_connected() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        client.handle_bytes(
            b":s 311 me alice ident host.example * :Alice\r\n",
            client.clock(),
        );
        client.handle_bytes(b":s 318 me alice :End of /WHOIS\r\n", client.clock());
        assert!(
            client
                .model()
                .whois(&client.isupport().fold("alice"))
                .is_some()
        );

        client.handle_disconnected();

        assert!(
            client
                .model()
                .whois(&client.isupport().fold("alice"))
                .is_none(),
            "a record from a connection that ended must not merge into the next one"
        );
    }

    #[test]
    fn a_server_naming_endless_nicks_cannot_grow_the_model_without_bound() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n", client.clock());
        for index in 0..500 {
            let line = alloc::format!(":s 311 me nick{index} ident host * :Someone\r\n");
            client.handle_bytes(line.as_bytes(), client.clock());
        }

        assert!(
            client.model().whois_records().count() <= 64,
            "the model holds what a host asked for, not what a server volunteered"
        );
    }
}
