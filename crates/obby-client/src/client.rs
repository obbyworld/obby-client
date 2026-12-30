//! The connection engine.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{Casemapping, Isupport, Message};

use crate::batch::Batches;
use crate::caps::Capabilities;
use crate::command::{Command, HistoryRange, SendOptions};
use crate::label::{DEFAULT_TIMEOUT_MS, Labels};
use crate::model::{ChatMessage, Model};
use crate::monitor::WatchList;
use crate::random::Random;
use crate::sasl::{Credentials, SaslFailure};
use crate::secret::Secret;
use crate::session::{self, Change, HistoryEdit};
use crate::timer::{DEAD_LINK_MS, Deadline, Now, Timers};

mod account;
mod bouncer;
#[cfg(feature = "voice")]
mod calls;
mod checks;
mod commands;
mod compose;
#[cfg(feature = "e2ee")]
mod encryption;
#[cfg(all(test, feature = "e2ee"))]
mod encryption_tests;
mod history;
mod inbound;
mod link;
mod listings;
mod login;
mod markers;
mod named_modes;
mod nick;
mod pacing;
mod persistence;
#[cfg(feature = "obby")]
mod push;
mod reads;
mod registration;
mod request;
mod resume;
mod sending;
#[cfg(feature = "obby")]
mod services;
#[cfg(test)]
mod testing;

use account::AccountRequests;
pub use account::{AccountUpdate, Registration, TwoFactorKind, TwoFactorRequest, TwoFactorUpdate};
pub use bouncer::{BouncerNetwork, BouncerRequest};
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
use pacing::Pacer;
pub use persistence::Persistence;
pub use reads::{State, TargetSummary, Watched};
pub use request::Refusal;
pub use resume::SavedTarget;
pub use sending::SendFailure;
use sending::Sending;
#[cfg(feature = "obby")]
pub use services::Services;

/// How far the connection has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[cfg_attr(feature = "ts", ts(rename = "ConnectionPhase"))]
pub enum Phase {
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
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct Config {
    /// The nick to register with.
    pub nick: String,
    /// The username sent in `USER`. Defaults to the nick.
    #[cfg_attr(feature = "ts", ts(as = "Option<String>", optional))]
    pub username: String,
    /// The realname sent in `USER`. Defaults to the nick.
    #[cfg_attr(feature = "ts", ts(as = "Option<String>", optional))]
    pub realname: String,
    /// The server password, sent as `PASS` before anything else.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub password: Option<Secret>,
    /// What to log in with. With this set the connection has an account or it stops.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub sasl: Option<Credentials>,
    /// An account to register on the way in. While this is set, [`Self::sasl`] waits.
    ///
    /// Once [`AccountUpdate::Registered`] says that the account exists, the host clears this and
    /// sets the login.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub register: Option<Registration>,
    /// The bouncer's network this connection is for, from [`BouncerNetwork::id`]. The bouncer keeps
    /// its channels, so a reconnect joins none.
    #[cfg_attr(feature = "ts", ts(optional))]
    pub bouncer_network: Option<String>,
    /// Send passwords and tokens over a link that is not encrypted, for a server the person said
    /// they trust that way.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub allow_insecure_login: bool,
    /// How many messages each channel and conversation keeps.
    #[cfg_attr(feature = "ts", ts(as = "Option<usize>", optional))]
    pub retention: usize,
    /// Nicks to fall back through when the server says ours is taken during registration.
    ///
    /// After this list we try the wanted nick with underscores, then with a number. We ask for the
    /// wanted nick again every minute, and at once when we see its owner leave it.
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>", optional))]
    pub alt_nicks: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self::new(String::new())
    }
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
#[non_exhaustive]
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
    /// [`Client::answer_login`].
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
        /// What the account asks for.
        setting: Persistence,
        /// True when the server does keep us online.
        active: bool,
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
        change: Change,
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
    /// A command we labelled never got its reply.
    CommandTimedOut {
        /// The command that went unanswered.
        command: String,
    },
    /// The set of commands the server allows us changed.
    #[cfg(feature = "obby")]
    AllowedCommandsChanged,
    /// What we know about a bot changed. Read it back from [`Client::bots`].
    #[cfg(feature = "obby")]
    BotsChanged {
        /// The bot the server told us about.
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
    /// The server said where one of its services is, or took that back.
    #[cfg(feature = "obby")]
    ServicesChanged {
        /// All of them, as they are now.
        services: Services,
    },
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
    /// The server signalled the call we are in, and [`State::call`] already shows it.
    ///
    /// The host handles the media plane: this carries the session descriptions and candidates it
    /// needs, and nothing that touches a track.
    #[cfg(feature = "voice")]
    Voice {
        /// The channel the call is in.
        channel: String,
        /// The frame.
        signal: crate::voice::Signal,
    },
    /// The call needs a new offer from us: create one, and send it with
    /// [`Client::send_voice_signal`].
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
    /// as a [`Change::MessageAdded`] with the same id.
    SendConfirmed {
        /// The host's id for it.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
    },
    /// A message sent with [`Command::Send`] did not arrive, or not all of it. The parts that did
    /// came before this as a [`Change::MessageAdded`] with the same id.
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
        /// The messages, oldest first, with every edit the page holds for them applied.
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
    /// The answer to [`Command::ListMasks`], once it is complete.
    MaskListed {
        /// The channel.
        channel: String,
        /// Which list: `b`, `e` or `I`.
        mode: char,
        /// What is on it.
        masks: Vec<ListedMask>,
    },
    /// The answer to [`Command::ListChannels`], once it is complete.
    ChannelListed {
        /// The channels.
        channels: Vec<ListedChannel>,
    },
    /// Every invitation link we have made. It comes for [`Command::ListInviteLinks`], and again
    /// after we make or delete one.
    InviteLinks {
        /// The links, in the order of the server.
        links: Vec<Invitation>,
    },
    /// The channel modes this server has, by name. It comes while we connect.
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
    },
    /// We did not send a command.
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
        message: Message,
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
}

/// One connection to one server, over any number of links.
///
/// It remembers the channels, their keys and the account from one link to the next, so a host makes
/// a new client for every other server.
pub struct Client {
    config: Config,
    phase: Phase,
    caps: Capabilities,
    isupport: Isupport,
    model: Model,
    batches: Batches,
    monitor: WatchList,
    /// Channel keys, so a rejoin after a reconnect is not refused for want of one.
    channel_keys: alloc::collections::BTreeMap<obby_proto::CaseFolded, Secret>,
    history: History,
    pending_joins: PendingJoins,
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
    labels: Labels<String>,
    sending: Sending,
    pacer: Pacer,
    markers: Markers,
    link: Link,
    monotonic_ms: u64,
    /// True from connecting until the first tick on that connection.
    clock_is_stale: bool,
    /// The latest instant seen, which stamps a line the server did not stamp itself.
    latest_ms: u64,
    /// True while we are skipping the remainder of a line that grew past what we will hold.
    discarding: bool,
    dropped_lines: u64,
    login: Login,
    account: AccountRequests,
    /// The attributes of each network of the bouncer, by its id.
    bouncer_networks: BTreeMap<String, BTreeMap<String, String>>,
    #[cfg(feature = "obby")]
    services: Services,
    /// The services whose token we asked for and did not get yet, oldest first.
    #[cfg(feature = "obby")]
    tokens_asked: Vec<String>,
    random: Option<Random>,
    /// How many nicks the server refused on this connection.
    nick_refusals: usize,
    /// Bytes read from the transport that do not yet form a whole line.
    partial: Vec<u8>,
    outbox: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
    #[cfg(feature = "e2ee")]
    chats: crate::e2ee::Chats,
    /// The raw lines we encrypted that the server has not echoed yet, or without `echo-message` the
    /// ones the host has not written yet.
    #[cfg(feature = "e2ee")]
    awaited: VecDeque<encryption::Sealed>,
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
    /// use obby_client::{Client, Config, Phase};
    ///
    /// let mut client = Client::new(Config::new("mynick"));
    /// assert_eq!(client.nick(), "mynick");
    /// assert_eq!(client.phase(), Phase::Disconnected);
    /// assert!(client.poll_transmit().is_none());
    /// ```
    pub fn new(config: Config) -> Self {
        let config = config.with_defaults();
        let mut model = Model::with_retention(config.retention);
        model.me.nick.clone_from(&config.nick);
        Self {
            model,
            latest_ms: 0,
            discarding: false,
            dropped_lines: 0,
            config,
            phase: Phase::Disconnected,
            caps: Capabilities::default(),
            isupport: Isupport::default(),
            batches: Batches::default(),
            monitor: WatchList::new(),
            channel_keys: alloc::collections::BTreeMap::new(),
            history: History::default(),
            pending_joins: PendingJoins::default(),
            listings: Listings::default(),
            named_modes: NamedModes::default(),
            metadata_subscriptions: Vec::new(),
            #[cfg(feature = "voice")]
            calls: crate::call::Calls::default(),
            #[cfg(feature = "obby")]
            commands: crate::extensions::Commands::new(),
            #[cfg(feature = "obby")]
            bots: crate::extensions::Bots::new(),
            timers: Timers::new(),
            labels: Labels::new(),
            sending: Sending::default(),
            pacer: Pacer::default(),
            markers: Markers::default(),
            link: Link::default(),
            monotonic_ms: 0,
            clock_is_stale: false,
            login: Login::default(),
            account: AccountRequests::default(),
            bouncer_networks: BTreeMap::new(),
            #[cfg(feature = "obby")]
            services: Services::default(),
            #[cfg(feature = "obby")]
            tokens_asked: Vec::new(),
            random: None,
            held_joins: Vec::new(),
            away: None,
            nick_refusals: 0,
            partial: Vec::new(),
            outbox: VecDeque::new(),
            events: VecDeque::new(),
            #[cfg(feature = "e2ee")]
            chats: crate::e2ee::Chats::new(),
            #[cfg(feature = "e2ee")]
            awaited: VecDeque::new(),
            #[cfg(feature = "e2ee")]
            reading: None,
        }
    }

    /// Advance the clock. Whatever has fallen due happens here.
    ///
    /// The host supplies both clocks because the engine has neither: the monotonic one drives every
    /// deadline, and the wall clock only stamps a message the server did not stamp itself.
    ///
    /// ```
    /// # use obby_client::{Client, Config, Now};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_connected(true);
    /// while client.poll_transmit().is_some() {}
    /// client.tick(Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// });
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
                Deadline::SteadyLink => self.link.backoff.reset(),
                Deadline::ReclaimNick => self.reclaim_nick(),
                Deadline::Typing(target, who) => self.expire_typing(&target, &who),
                #[cfg(feature = "voice")]
                Deadline::Call => self.tick_call(),
            }
        }

        for command in self.labels.expire(now.monotonic_ms) {
            self.events.push_back(Event::CommandTimedOut { command });
        }
        for channel in self.pending_joins.expire(now.monotonic_ms) {
            self.rejoin(channel);
        }
        #[cfg(feature = "e2ee")]
        self.encryption_tick();
        self.chase_sends();
        self.expire_history();
        self.release_paced();
    }

    /// When [`Client::tick`] next has something to do, as a monotonic instant.
    ///
    /// A host can sleep until exactly then rather than waking on a fixed interval. A new connection
    /// is due at once, because its deadlines count from the first tick on it.
    pub fn poll_timeout(&self) -> Option<u64> {
        if self.clock_is_stale {
            return Some(self.monotonic_ms);
        }
        [
            self.timers.next(),
            self.labels.next_deadline(),
            self.pending_joins.next_deadline(),
            self.sending.next_deadline(),
            self.history.next_deadline(),
            self.pacer.next_at(),
            #[cfg(feature = "e2ee")]
            self.chats.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Join a channel, with its key when it has one.
    ///
    /// ```
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.join("#obby", None);
    /// client.join("#staff", Some("hunter2".into()));
    ///
    /// assert_eq!(client.poll_transmit(), Some(b"JOIN #obby\r\n".to_vec()));
    /// assert_eq!(client.poll_transmit(), Some(b"JOIN #staff hunter2\r\n".to_vec()));
    /// ```
    pub fn join(&mut self, channel: impl Into<String>, key: Option<Secret>) {
        self.command(Command::Join {
            channel: channel.into(),
            key,
        });
    }

    /// Leave a channel, with a reason the others in it see.
    pub fn part(&mut self, channel: impl Into<String>, reason: Option<String>) {
        self.command(Command::Part {
            channel: channel.into(),
            reason,
        });
    }

    /// Say something to a channel or a person, under an id of the host's own.
    ///
    /// It ends in exactly one [`Event::SendConfirmed`] or [`Event::SendFailed`] with that id,
    /// whatever the server supports and even when the connection drops.
    ///
    /// ```
    /// # use obby_client::{Client, Config, SendOptions};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_bytes(b":irc.example.org 001 mynick :Welcome\r\n");
    /// client.send(1, "#obby", "hello there", SendOptions::default());
    ///
    /// assert_eq!(
    ///     client.poll_transmit(),
    ///     Some(b"PRIVMSG #obby :hello there\r\n".to_vec()),
    /// );
    /// ```
    pub fn send(
        &mut self,
        id: u64,
        target: impl Into<String>,
        text: impl Into<Secret>,
        options: SendOptions,
    ) {
        self.command(Command::Send {
            id,
            target: target.into(),
            text: text.into(),
            options,
        });
    }

    /// Change our nick.
    pub fn set_nick(&mut self, nick: impl Into<String>) {
        self.command(Command::SetNick { nick: nick.into() });
    }

    /// Set a channel's topic, or ask for the current one with `None`.
    pub fn set_topic(&mut self, channel: impl Into<String>, topic: Option<String>) {
        self.command(Command::SetTopic {
            channel: channel.into(),
            topic,
        });
    }

    /// Go away with a message, or come back with `None`.
    pub fn set_away(&mut self, message: Option<String>) {
        self.command(Command::SetAway { message });
    }

    /// Tell a target we are composing, paused, or done.
    pub fn set_typing(&mut self, target: impl Into<String>, state: crate::command::Typing) {
        self.command(Command::SetTyping {
            target: target.into(),
            state,
        });
    }

    /// React to a message with an emoji.
    pub fn add_reaction(
        &mut self,
        target: impl Into<String>,
        msgid: impl Into<String>,
        emoji: impl Into<String>,
    ) {
        self.command(Command::AddReaction {
            target: target.into(),
            msgid: msgid.into(),
            emoji: emoji.into(),
        });
    }

    /// Take one of our reactions back.
    pub fn remove_reaction(
        &mut self,
        target: impl Into<String>,
        msgid: impl Into<String>,
        emoji: impl Into<String>,
    ) {
        self.command(Command::RemoveReaction {
            target: target.into(),
            msgid: msgid.into(),
            emoji: emoji.into(),
        });
    }

    /// Ask the server to redact a message.
    pub fn redact_message(
        &mut self,
        target: impl Into<String>,
        msgid: impl Into<String>,
        reason: Option<String>,
    ) {
        self.command(Command::RedactMessage {
            target: target.into(),
            msgid: msgid.into(),
            reason,
        });
    }

    /// Move our read marker in a target, at a time in milliseconds since the Unix epoch.
    pub fn mark_read(&mut self, target: impl Into<String>, at_ms: u64) {
        self.command(Command::MarkRead {
            target: target.into(),
            at_ms,
        });
    }

    /// Ask for a page of history, under an id of the host's own.
    ///
    /// It ends in exactly one [`Event::HistoryPage`] or [`Event::HistoryFailed`] with that id,
    /// whatever the server does and even when the connection drops.
    pub fn history(&mut self, id: u64, target: impl Into<String>, range: HistoryRange, limit: u16) {
        self.command(Command::History {
            id,
            target: target.into(),
            range,
            limit,
        });
    }

    /// Set one of our own metadata keys, or clear it with `None`.
    pub fn set_metadata(&mut self, key: impl Into<String>, value: Option<String>) {
        self.command(Command::SetMetadata {
            target: None,
            key: key.into(),
            value,
        });
    }

    /// Subscribe to the metadata keys we want told about.
    pub fn subscribe_metadata(&mut self, keys: Vec<String>) {
        self.command(Command::SubscribeMetadata { keys });
    }

    /// Ask the server everything it will say about someone.
    ///
    /// The record lands in the model under the folded nick and arrives as one
    /// [`Change::WhoisReceived`] when the reply finishes.
    pub fn whois(&mut self, nick: impl Into<String>) {
        self.command(Command::Whois { nick: nick.into() });
    }

    /// Rename a channel, keeping everyone in it and everything said in it.
    pub fn rename_channel(
        &mut self,
        channel: impl Into<String>,
        new_name: impl Into<String>,
        reason: Option<String>,
    ) {
        self.command(Command::RenameChannel {
            channel: channel.into(),
            new_name: new_name.into(),
            reason,
        });
    }

    /// Make an invitation link to a channel, or to the network when no channel is named.
    pub fn create_invite_link(&mut self, channel: Option<String>, description: Option<String>) {
        self.command(Command::CreateInviteLink {
            channel,
            description,
        });
    }

    /// Ask for the invitation links we have made.
    pub fn list_invite_links(&mut self) {
        self.command(Command::ListInviteLinks);
    }

    /// Withdraw an invitation link.
    pub fn delete_invite_link(&mut self, share_id: impl Into<String>) {
        self.command(Command::DeleteInviteLink {
            share_id: share_id.into(),
        });
    }

    /// Redeem an invitation code. Only before registering, which is the point of it.
    pub fn redeem_invite_code(&mut self, code: impl Into<String>) {
        self.command(Command::RedeemInviteCode { code: code.into() });
    }

    /// Mint a bearer token for one of the network's services, such as its file host.
    ///
    /// The token comes back as an [`Event::AuthToken`].
    #[cfg(feature = "obby")]
    pub fn generate_token(&mut self, service: impl Into<String>) {
        self.command(Command::GenerateToken {
            service: service.into(),
        });
    }

    /// Watch nicks, so we hear when they come online.
    pub fn watch_nicks(&mut self, nicks: Vec<String>) {
        self.command(Command::WatchNicks { nicks });
    }

    /// Stop watching nicks.
    pub fn unwatch_nicks(&mut self, nicks: Vec<String>) {
        self.command(Command::UnwatchNicks { nicks });
    }

    /// Send one voice signalling frame, starting a call with `Join` and ending it with `Leave`.
    ///
    /// Wait for [`Change::ChannelJoined`] before joining the call in a channel, after a reconnect
    /// too: the model lists the channels we had while the server still has to let us back in.
    ///
    /// We drop a frame for a call we are not in, because the call may have ended before the host
    /// heard about it.
    ///
    /// We keep one offer in flight at a time and settle it when both sides offer at once. The host
    /// owns the peer connection, and has to:
    ///
    /// - Handle the events of a call one at a time, finishing the work of each before the next.
    /// - Build a new peer connection on `Joined`, with the TURN servers it carries. Which of them to
    ///   trust is the host's decision, since every relay it connects to learns the user's address:
    ///   compare each with the domain of the IRC server, and ask the person about any other.
    /// - On [`Event::CallOfferNeeded`] and on `Offer`, first roll back a local offer that has no
    ///   answer. An `Error` alone says nothing about the offer, since any request can cause one.
    /// - Create and send an offer when [`Event::CallOfferNeeded`] arrives, and at no other time. The
    ///   first one arrives with the call, and [`Client::request_call_offer`] asks for another.
    /// - On `Offer`, apply it, create an answer and send that.
    /// - Send `Leave` when it cannot create an offer or an answer, because the call waits for one.
    /// - Close the peer connection on [`Event::CallEnded`].
    #[cfg(feature = "voice")]
    pub fn send_voice_signal(&mut self, channel: impl Into<String>, signal: crate::voice::Signal) {
        self.command(Command::SendVoiceSignal {
            channel: channel.into(),
            signal,
        });
    }

    /// Ask for a new offer once the call can take one, because our tracks changed.
    ///
    /// [`Event::CallOfferNeeded`] says when to make it.
    #[cfg(feature = "voice")]
    pub fn request_call_offer(&mut self, channel: impl Into<String>) {
        self.command(Command::RequestCallOffer {
            channel: channel.into(),
        });
    }

    /// Leave the server, with a reason the others see.
    pub fn quit(&mut self, reason: Option<String>) {
        self.command(Command::Quit { reason });
    }

    /// Send one raw protocol line, for anything this API does not name.
    pub fn send_raw_line(&mut self, line: impl Into<Secret>) {
        self.command(Command::SendRawLine { line: line.into() });
    }

    fn is_member(&self, channel: &obby_proto::CaseFolded) -> bool {
        self.model
            .channel(channel)
            .is_some_and(|channel| channel.members.contains_key(&self.our_key()))
    }

    /// Send a command and correlate whatever the server sends back with it.
    ///
    /// Returns the label when `labeled-response` is in force. Without that capability the command
    /// still goes out, unlabelled, because a server that does not support it would only be confused
    /// by the tag.
    pub fn send_line_labeled(&mut self, message: &Message) -> Option<String> {
        self.send_labeled(message).ok().flatten()
    }

    /// Send a command with a label when the server takes one, and `Err` when the line was refused.
    fn send_labeled(&mut self, message: &Message) -> Result<Option<String>, ()> {
        if !self.caps.has("labeled-response") {
            return if self.send_line(message) {
                Ok(None)
            } else {
                Err(())
            };
        }
        let label = self.labels.generate();
        let mut message = message.clone();
        message
            .tags
            .set(obby_proto::Tag::new("label", label.clone()));
        if !self.send_line(&message) {
            return Err(());
        }
        self.labels.register(
            label.clone(),
            self.monotonic_ms.saturating_add(DEFAULT_TIMEOUT_MS),
            message.command.clone(),
        );
        Ok(Some(label))
    }

    /// Feed whatever the transport read. Partial lines are held until the rest arrives.
    ///
    /// ```
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    ///
    /// // a socket read splits wherever it likes, and the engine holds the remainder
    /// client.handle_bytes(b"PING :ab");
    /// assert!(client.poll_transmit().is_none());
    ///
    /// client.handle_bytes(b"c\r\n");
    /// assert_eq!(client.poll_transmit(), Some(b"PONG abc\r\n".to_vec()));
    /// ```
    pub fn handle_bytes(&mut self, data: &[u8]) {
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
            if let Ok(message) = Message::parse(&text) {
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
    /// # use obby_client::{Client, Config};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_connected(true);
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
    /// # use obby_client::{Client, Config, Event};
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.handle_bytes(b":irc.example.org 001 mynick :Welcome\r\n");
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
        self.events.pop_front()
    }

    /// Queue a message to be written. Use this for anything the engine does not model yet.
    ///
    /// A line holding a CR, LF or NUL is refused with [`Event::LineRefused`] and returns false,
    /// because the server would read whatever follows the break as a command of its own. So is one
    /// without a command, because a server can skip the gap and take the first parameter for it.
    ///
    /// Text for somebody whose chat is encrypted goes out encrypted, or is refused with
    /// `Event::MessageWithheld`.
    pub fn send_line(&mut self, message: &Message) -> bool {
        #[cfg(feature = "e2ee")]
        if let Some(is_out) = self.send_privately(message) {
            return is_out;
        }
        self.write_counted(message)
    }

    /// Write a line and count it against what the server takes.
    fn write_counted(&mut self, message: &Message) -> bool {
        let is_out = self.write_line(message);
        if is_out {
            let bytes = self.outbox.back().map_or(0, Vec::len);
            self.pacer.spend(bytes, self.monotonic_ms);
        }
        is_out
    }

    fn write_line(&mut self, message: &Message) -> bool {
        if self.link.halted {
            return false;
        }
        let line = alloc::format!("{message}");
        if line.contains(['\r', '\n', '\0']) || Message::parse(&line).is_err() {
            self.events.push_back(Event::LineRefused {
                command: message.command.clone(),
            });
            return false;
        }
        let mut line = line.into_bytes();
        line.extend_from_slice(b"\r\n");
        self.outbox.push_back(line);
        true
    }

    /// How far registration has got.
    pub fn phase(&self) -> Phase {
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

    /// The commands the server says we may currently use.
    ///
    /// Empty until the server sends its list, which it does on connect and again whenever what we
    /// may do changes, such as after an `OPER`.
    #[cfg(feature = "obby")]
    pub fn allowed_commands(&self) -> &crate::extensions::Commands {
        &self.commands
    }

    /// The bots the server has told us about, keyed by their folded nick.
    #[cfg(feature = "obby")]
    pub fn bots(&self) -> &crate::extensions::Bots {
        &self.bots
    }

    /// Who we are watching for coming online, and who is here.
    pub fn watch_list(&self) -> &WatchList {
        &self.monitor
    }

    /// Everything the connection knows: channels, members, conversations, messages.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// The casemapping to fold nicks and channel names with, from ISUPPORT.
    pub fn casemapping(&self) -> Casemapping {
        self.isupport.casemapping()
    }

    fn handle_message(&mut self, message: Message) {
        if self.link.halted {
            return;
        }
        self.labels.resolve(&message);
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
    fn dispatch(&mut self, message: &Message) {
        if self.handle_refused_join(message)
            || self.settle_refused(message)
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
            self.write_line(&Message::new("PONG", [token]));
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
        if matches!(message.command.as_str(), "432" | "433" | "436" | "437") {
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

    fn handle_isupport(&mut self, message: &Message) {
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
                && self.phase == Phase::Registered
                && core::mem::replace(&mut self.link.casemapping_is_settled, true)
            {
                continue;
            }
            let applied = self.isupport.apply(token);
            #[cfg(feature = "obby")]
            self.note_service_token(&applied.name, applied.value.as_deref());
            self.events.push_back(Event::IsupportToken {
                token: applied.name,
                value: applied.value,
            });
        }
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
            for (from, to) in self.model.refold(casemapping) {
                let counts = session::counts(&mut self.context(None), &to);
                let merged = if self.isupport.is_channel(&to) {
                    Change::ChannelRenamed { from, to }
                } else {
                    Change::NickChanged { from, to }
                };
                for change in core::iter::once(merged).chain(counts) {
                    self.events.push_back(Event::ModelChanged { change });
                }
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

    #[test]
    fn registration_starts_with_cap_ls_then_nick_and_user() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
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
        client.handle_connected(true);
        let sent = drain(&mut client);
        let pass = sent.find("PASS").expect("pass is sent");
        let nick = sent.find("NICK").expect("nick is sent");
        assert!(pass < nick);
    }

    #[test]
    fn answers_ping_with_the_same_token() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b"PING :abc123\r\n");
        assert_eq!(drain(&mut client), "PONG abc123\r\n");
    }

    #[test]
    fn holds_a_partial_line_until_the_rest_arrives() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b"PING :ab");
        assert_eq!(drain(&mut client), "");
        client.handle_bytes(b"c\r\n");
        assert_eq!(drain(&mut client), "PONG abc\r\n");
    }

    #[test]
    fn ends_a_line_at_a_lone_cr_or_lf() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b"PING :a\rPING :b\nPING :c\r");
        client.handle_bytes(b"\n");
        assert_eq!(drain(&mut client), "PONG a\r\nPONG b\r\nPONG c\r\n");
        assert_eq!(client.dropped_lines(), 0, "an empty line is not a bad one");
    }

    #[test]
    fn refuses_to_send_a_line_with_a_break_or_nul() {
        let mut client = Client::new(Config::new("me"));
        client.send_raw_line("PRIVMSG #c :hi\nQUIT");
        client.part("#c", Some("bye\0".to_string()));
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
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s CAP * ACK :message-tags\r\n");
        drain(&mut client);
        client.add_reaction("#c", "m1", "a b;c\\d\r\n");
        assert_eq!(
            drain(&mut client),
            "@+draft/react=a\\sb\\:c\\\\d\\r\\n;+draft/reply=m1 TAGMSG #c\r\n"
        );
    }

    #[test]
    fn a_topic_is_one_line_whatever_was_typed() {
        let mut client = Client::new(Config::new("me"));
        client.set_topic("#c", Some("new\n\ntopic\r".to_string()));
        assert_eq!(drain(&mut client), "TOPIC #c :new topic\r\n");
    }

    #[test]
    fn survives_a_line_that_is_not_utf8() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b"PING :\xff\xfe\r\n");
        assert!(drain(&mut client).starts_with("PONG"));
    }

    #[test]
    fn does_not_end_negotiation_until_every_request_is_answered() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        drain(&mut client);

        client.handle_bytes(b":s CAP * LS :multi-prefix away-notify\r\n");
        assert_eq!(
            drain(&mut client),
            "CAP REQ :multi-prefix away-notify\r\n",
            "a server slows down a client that sends a line for each name"
        );

        client.handle_bytes(b":s CAP * ACK :multi-prefix\r\n");
        assert_eq!(client.phase(), Phase::Negotiating);

        client.handle_bytes(b":s CAP * NAK :away-notify\r\n");
        assert_eq!(client.phase(), Phase::Registering);
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn one_refused_capability_takes_no_other_down_with_it() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :multi-prefix away-notify\r\n");
        drain(&mut client);

        client.handle_bytes(b":s CAP * NAK :multi-prefix away-notify never-asked\r\n");
        assert_eq!(
            drain(&mut client),
            "CAP REQ multi-prefix\r\nCAP REQ away-notify\r\n"
        );
        client.handle_bytes(b":s CAP * NAK :multi-prefix\r\n:s CAP * ACK :away-notify\r\n");
        assert!(client.capabilities().has("away-notify"));
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn a_long_request_is_cut_into_lines_a_server_can_repeat() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        drain(&mut client);
        let all = crate::WANTED_CAPS.join(" ");
        client.handle_bytes(alloc::format!(":s CAP * LS :{all}\r\n").as_bytes());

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
        client.handle_connected(true);
        drain(&mut client);

        client.handle_bytes(b":s CAP * LS * :multi-prefix\r\n");
        assert_eq!(
            drain(&mut client),
            "",
            "a continuation must not trigger a request"
        );

        client.handle_bytes(b":s CAP * LS :away-notify\r\n");
        let requested = drain(&mut client);
        assert!(requested.contains("multi-prefix"));
        assert!(requested.contains("away-notify"));
    }

    #[test]
    fn ends_negotiation_when_the_server_offers_nothing_we_want() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        drain(&mut client);
        client.handle_bytes(b":s CAP * LS :some-cap-we-do-not-know\r\n");
        assert_eq!(drain(&mut client), "CAP END\r\n");
    }

    #[test]
    fn cap_new_requests_a_late_capability() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        drain(&mut client);
        client.handle_bytes(b":s CAP * LS :\r\n");
        drain(&mut client);
        client.handle_bytes(b":s CAP * NEW :away-notify\r\n");
        assert!(drain(&mut client).contains("CAP REQ away-notify"));
    }

    #[test]
    fn takes_the_nick_the_server_gives_us() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me_ :Welcome\r\n");
        assert_eq!(client.nick(), "me_");
        assert_eq!(client.phase(), Phase::Registered);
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
                .map(|event| match event {
                    Event::IsupportToken { token, value } => (token, value),
                    other => panic!("expected only ISUPPORT events, got {other:?}"),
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
        client.handle_bytes(b":s 005 me CASEMAPPING=ascii :are supported\r\n");
        assert_eq!(client.casemapping(), Casemapping::Ascii);
        client.handle_bytes(b":s 005 me -CASEMAPPING :are supported\r\n");
        assert_eq!(client.casemapping(), Casemapping::Rfc1459);
    }

    #[test]
    fn walks_the_fallback_nicks_then_appends_underscores() {
        let mut config = Config::new("me");
        config.alt_nicks = alloc::vec!["me2".to_string(), "me3".to_string()];
        let mut client = Client::new(config);
        client.handle_connected(true);
        drain(&mut client);

        client.handle_bytes(b":s 433 * me :Nickname is already in use\r\n");
        assert_eq!(drain(&mut client), "NICK me2\r\n");
        client.handle_bytes(b":s 433 * me2 :Nickname is already in use\r\n");
        assert_eq!(drain(&mut client), "NICK me3\r\n");
        client.handle_bytes(b":s 433 * me3 :Nickname is already in use\r\n");
        assert_eq!(drain(&mut client), "NICK me_\r\n", "the list is exhausted");
        assert_eq!(client.nick(), "me_");
    }

    #[test]
    fn a_rename_refused_after_registration_is_the_hosts_problem() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        events(&mut client);
        client.handle_bytes(b":s 433 me taken :Nickname is already in use\r\n");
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
        client.handle_bytes(b":s 375 me :- message of the day -\r\n");
        let Some(Event::RawLine { message }) = client.poll_event() else {
            panic!("an unmodelled line must still reach the host");
        };
        assert!(message.is("375"));
    }

    #[test]
    fn a_message_reaches_the_model_through_the_whole_path() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        client.handle_bytes(b"@msgid=x1 :bob!u@h PRIVMSG #obby :hello\r\n");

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
                change: Change::MessageAdded { .. }
            }
        )));
    }

    #[test]
    fn registering_tells_the_model_who_we_are() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me_ :Welcome\r\n");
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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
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
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n");
        client.handle_bytes(b"@batch=m :bob!u@h PRIVMSG #obby :first line\r\n");
        client.handle_bytes(b"@batch=m :bob!u@h PRIVMSG #obby :second line\r\n");
        client.handle_bytes(b":s BATCH -m\r\n");

        assert_eq!(
            texts(&client),
            vec!["first line\nsecond line".to_string()],
            "a paragraph the server split must not reach the host as several messages"
        );
    }

    #[test]
    fn a_concat_tagged_line_continues_the_one_before_it() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n");
        client.handle_bytes(b"@batch=m :bob!u@h PRIVMSG #obby :one long \r\n");
        client
            .handle_bytes(b"@batch=m;draft/multiline-concat :bob!u@h PRIVMSG #obby :sentence\r\n");
        client.handle_bytes(b":s BATCH -m\r\n");

        assert_eq!(texts(&client), vec!["one long sentence".to_string()]);
    }

    #[test]
    fn a_line_of_another_kind_inside_a_multiline_batch_stays_its_own_message() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +m draft/multiline #obby\r\n");
        client.handle_bytes(b"@batch=m :bob!u@h PRIVMSG #obby :spoken\r\n");
        client.handle_bytes(b"@batch=m :bob!u@h NOTICE #obby :noticed\r\n");
        client.handle_bytes(b":s BATCH -m\r\n");

        assert_eq!(
            texts(&client),
            vec!["spoken".to_string(), "noticed".to_string()]
        );
    }

    #[test]
    fn a_batched_line_is_held_until_the_batch_closes() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +h chathistory #obby\r\n");
        client.handle_bytes(b"@batch=h;msgid=1 :bob!u@h PRIVMSG #obby :held\r\n");
        assert!(
            texts(&client).is_empty(),
            "history must land as one block, not trickle in"
        );

        client.handle_bytes(b":s BATCH -h\r\n");
        assert_eq!(texts(&client), ["held"]);
    }

    #[test]
    fn history_is_marked_as_replayed_and_live_traffic_is_not() {
        let mut client = registered();
        client.handle_bytes(b"@msgid=live :bob!u@h PRIVMSG #obby :now\r\n");
        client.handle_bytes(b":s BATCH +h chathistory #obby\r\n");
        client.handle_bytes(b"@batch=h;msgid=old :bob!u@h PRIVMSG #obby :before\r\n");
        client.handle_bytes(b":s BATCH -h\r\n");

        let folded = client.isupport().fold("#obby");
        let channel = client.model().channel(&folded).expect("channel");
        assert_eq!(channel.log.get("live").map(|m| m.historical), Some(false));
        assert_eq!(channel.log.get("old").map(|m| m.historical), Some(true));
    }

    #[test]
    fn a_batch_nested_inside_history_is_still_history() {
        let mut client = registered();
        client.handle_bytes(b":s BATCH +outer chathistory #obby\r\n");
        client.handle_bytes(b"@batch=outer :s BATCH +inner netsplit a.net b.net\r\n");
        client.handle_bytes(b"@batch=inner;msgid=n1 :bob!u@h PRIVMSG #obby :inside\r\n");
        client.handle_bytes(b":s BATCH -inner\r\n");
        client.handle_bytes(b":s BATCH -outer\r\n");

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
        client.handle_bytes(b"@batch=never-opened;msgid=x :bob!u@h PRIVMSG #obby :orphan\r\n");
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
            client.handle_bytes(b":s BATCH +h chathistory #obby\r\n");
            client.handle_bytes(b"@batch=h;msgid=dup :bob!u@h PRIVMSG #obby :again\r\n");
            client.handle_bytes(b":s BATCH -h\r\n");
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
        client.handle_connected(true);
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

        client.handle_bytes(b":s PONG me :me\r\n");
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

        client.handle_bytes(b"@only-tags\r\n:half a line");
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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        client.handle_bytes(b"@msgid=x :bob!u@h PRIVMSG #obby :hello\r\n");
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

    #[test]
    fn a_command_is_labelled_only_when_the_server_can_correlate_it() {
        let mut client = Client::new(Config::new("me"));
        assert_eq!(
            client.send_line_labeled(&Message::new("WHO", ["#obby"])),
            None,
            "labelling a server that never agreed to it only confuses it"
        );
        assert_eq!(sent(&mut client), "WHO #obby\r\n");

        client.handle_connected(true);
        sent(&mut client);
        client.handle_bytes(b":s CAP * LS :labeled-response\r\n");
        client.handle_bytes(b":s CAP * ACK :labeled-response\r\n");
        sent(&mut client);

        let label = client
            .send_line_labeled(&Message::new("WHO", ["#obby"]))
            .expect("the capability is in force");
        assert_eq!(
            sent(&mut client),
            alloc::format!("@label={label} WHO #obby\r\n")
        );
    }

    #[test]
    fn a_labelled_command_that_is_never_answered_times_out() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :labeled-response\r\n");
        client.handle_bytes(b":s CAP * ACK :labeled-response\r\n");
        client.send_line_labeled(&Message::new("WHO", ["#obby"]));
        events(&mut client);

        client.tick(at(DEFAULT_TIMEOUT_MS));
        assert_eq!(
            events(&mut client),
            [Event::CommandTimedOut {
                command: "WHO".to_string()
            }]
        );
    }

    #[test]
    fn an_answered_command_does_not_time_out() {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :labeled-response\r\n");
        client.handle_bytes(b":s CAP * ACK :labeled-response\r\n");
        let label = client
            .send_line_labeled(&Message::new("WHO", ["#obby"]))
            .expect("labelled");
        client.handle_bytes(alloc::format!("@label={label} :s 315 me #obby :End\r\n").as_bytes());
        events(&mut client);

        client.tick(at(DEFAULT_TIMEOUT_MS));
        assert!(
            !events(&mut client)
                .iter()
                .any(|e| matches!(e, Event::CommandTimedOut { .. }))
        );
    }
}

/// Regression tests for defects found in review. Each names the input that used to break it.
#[cfg(test)]
mod hostile_input_tests {
    use super::*;

    fn registered() -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# STATUSMSG=@+ PREFIX=(ov)@+ :are supported\r\n");
        while client.poll_event().is_some() {}
        client
    }

    #[test]
    fn a_stream_with_no_newline_does_not_grow_without_bound() {
        let mut client = Client::new(Config::new("me"));
        for _ in 0..32 {
            client.handle_bytes(&[b'A'; 8192]);
        }
        assert!(
            client.dropped_lines() > 0,
            "an oversized line has to be given up on, not accumulated"
        );

        client.handle_bytes(b"\r\n:s 001 me :Welcome\r\n");
        assert_eq!(
            client.phase(),
            Phase::Registered,
            "the connection keeps working once the oversized line is behind us"
        );
    }

    #[test]
    fn an_absurd_server_time_does_not_take_the_process_down() {
        let mut client = registered();
        client.handle_bytes(
            b"@time=99999999999999999-01-01T00:00:00.000Z :bob!u@h PRIVMSG me :hi\r\n",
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
        client.handle_bytes(b":bob!u@h JOIN #ghost\r\n");
        client.handle_bytes(b":bob!u@h TOPIC #ghost :not ours\r\n");
        client.handle_bytes(b":s 353 me = #ghost :@bob\r\n");
        client.handle_bytes(b":s 332 me #ghost :still not ours\r\n");
        client.handle_bytes(b":bob!u@h MODE #ghost +m\r\n");
        assert_eq!(
            client.model().channels().count(),
            0,
            "a server naming channels we are not in would otherwise grow the model without limit"
        );
    }

    #[test]
    fn a_status_message_still_belongs_to_its_channel() {
        let mut client = registered();
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        client.handle_bytes(b"@msgid=s1 :bob!u@h PRIVMSG @#obby :ops only\r\n");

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
    use crate::command::Typing;

    fn ready(caps: &[u8]) -> Client {
        let mut client = Client::new(Config::new("me"));
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :echo-message labeled-response\r\n");
        client.handle_bytes(caps);
        client.handle_bytes(b":s CAP * ACK :message-tags draft/message-redaction draft/metadata-2 draft/channel-rename obby.world/invitation draft/authtoken draft/chathistory draft/read-marker\r\n");
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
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
        client.command(Command::Join {
            channel: "#secret".to_string(),
            key: Some("hunter2".into()),
        });
        client.command(Command::Part {
            channel: "#obby".to_string(),
            reason: Some("see you".to_string()),
        });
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
        client.command(Command::SetTopic {
            channel: "#obby".to_string(),
            topic: None,
        });
        assert!(
            sent(&mut client).contains("TOPIC #obby :"),
            "an empty trailing parameter clears the topic; omitting it would only ask what it is"
        );
    }

    #[test]
    fn a_reaction_names_the_message_it_reacts_to() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.command(Command::AddReaction {
            target: "#obby".to_string(),
            msgid: "m1".to_string(),
            emoji: "👍".to_string(),
        });
        let sent = sent(&mut client);
        assert!(sent.contains("+draft/react=👍"));
        assert!(sent.contains("+draft/reply=m1"));
        assert!(sent.contains("TAGMSG #obby"));
    }

    #[test]
    fn typing_says_how_far_along_we_are() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.command(Command::SetTyping {
            target: "#obby".to_string(),
            state: Typing::Active,
        });
        assert!(sent(&mut client).contains("+typing=active"));
    }

    #[test]
    fn an_invitation_to_the_network_still_carries_its_description() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.command(Command::CreateInviteLink {
            channel: None,
            description: Some("for the team".to_string()),
        });
        assert!(
            sent(&mut client).contains("INVITELINK CREATE * :for the team"),
            "the channel is positional, so the network needs the star the server itself uses"
        );

        client.command(Command::CreateInviteLink {
            channel: None,
            description: None,
        });
        assert!(sent(&mut client).contains("INVITELINK CREATE\r\n"));

        client.command(Command::CreateInviteLink {
            channel: Some("#obby".to_string()),
            description: None,
        });
        assert!(sent(&mut client).contains("INVITELINK CREATE #obby"));
    }

    #[test]
    fn the_rest_of_the_invitation_commands_travel_whole() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.command(Command::ListInviteLinks);
        client.command(Command::DeleteInviteLink {
            share_id: "abc123".to_string(),
        });
        client.command(Command::RedeemInviteCode {
            code: "abc123".to_string(),
        });
        client.command(Command::Whois {
            nick: "bob".to_string(),
        });
        client.command(Command::RenameChannel {
            channel: "#obby".to_string(),
            new_name: "#obby-world".to_string(),
            reason: Some("tidying up".to_string()),
        });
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
        client.handle_bytes(b":s TOKEN REVOKED filehost\r\n");
        assert!(
            events(&mut client)
                .iter()
                .any(|event| matches!(event, Event::RawLine { .. }))
        );
    }

    #[test]
    fn a_raw_line_that_will_not_parse_is_not_sent() {
        let mut client = ready(b":s CAP * NAK :echo-message\r\n");
        client.command(Command::SendRawLine {
            line: Secret::default(),
        });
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
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :draft/chathistory\r\n");
        client.handle_bytes(b":s CAP * ACK :draft/chathistory\r\n");
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        client.handle_bytes(b":me!u@h JOIN #other\r\n");
        client.handle_bytes(b":bob!u@h JOIN #obby\r\n");
        client.handle_bytes(b"@msgid=last :bob!u@h PRIVMSG #obby :before the drop\r\n");
        while client.poll_event().is_some() {}
        sent(&mut client);
        client
    }

    #[test]
    fn a_reconnect_rejoins_every_channel() {
        let mut client = established();
        client.handle_disconnected();
        client.handle_connected(true);
        sent(&mut client);

        client.handle_bytes(b":s CAP * LS :draft/chathistory\r\n");
        client.handle_bytes(b":s CAP * ACK :draft/chathistory\r\n");
        client.handle_bytes(b":s 001 me :Welcome back\r\n");
        let replay = sent(&mut client);

        assert!(replay.contains("JOIN #obby"));
        assert!(replay.contains("JOIN #other"));
    }

    #[test]
    fn a_reconnect_joins_each_channel_once() {
        let mut client = established();
        client.handle_disconnected();
        client.handle_connected(true);
        client.handle_bytes(b":s CAP * LS :\r\n:s 001 me :Welcome back\r\n");
        sent(&mut client);

        client.join("#OBBY", None);
        client.join("#new", None);
        client.join("#new", None);
        assert_eq!(sent(&mut client), "JOIN #new\r\n");

        client.handle_bytes(b":s 474 me #other :Cannot join channel (+b)\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        sent(&mut client);
        client.join("#other", None);
        client.join("#obby", None);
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
            client.join(channel, None);
        }
        client.handle_bytes(b":s FAIL JOIN CHANNEL_CLOSED #fail :closed\r\n");
        client.handle_bytes(b":s 470 me #linked #overflow :Forwarding\r\n");
        sent(&mut client);
        client.join("#fail", None);
        client.join("#linked", None);
        client.join("#silent", None);
        assert_eq!(sent(&mut client), "JOIN #fail\r\nJOIN #linked\r\n");

        client.tick(Now {
            monotonic_ms: DEFAULT_TIMEOUT_MS,
            unix_ms: 0,
        });
        sent(&mut client);
        client.join("#silent", None);
        assert_eq!(sent(&mut client), "JOIN #silent\r\n");
    }

    #[test]
    fn a_join_for_a_channel_we_are_in_never_waits() {
        let mut client = established();
        client.handle_bytes(b":s 353 me = #obby :me bob\r\n:s 366 me #obby :End\r\n");
        sent(&mut client);
        client.join("#obby", None);
        client.join("#obby", None);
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
        client.handle_connected(true);
        sent(&mut client);
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        assert_eq!(sent(&mut client), "", "there is nothing to resume into");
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
        client.handle_bytes(raw);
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
        client.handle_bytes(b":s FAIL\r\n");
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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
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
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n");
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
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n");
        client.handle_bytes(b"@+typing=done :bob!u@h TAGMSG #obby\r\n");
        assert_eq!(typing_in(&client, "#obby"), 0);
    }

    #[test]
    fn typing_goes_stale_on_its_own() {
        let mut client = joined();
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n");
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
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n");
        while client.poll_event().is_some() {}
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG #obby\r\n");
        assert!(
            client.poll_event().is_none(),
            "the indicator repeats on a timer, and reporting each repeat makes it flicker"
        );
    }

    #[test]
    fn typing_at_us_belongs_to_the_conversation_with_the_sender() {
        let mut client = joined();
        client.handle_bytes(b":bob!u@h PRIVMSG me :hi\r\n");
        client.handle_bytes(b"@+typing=active :bob!u@h TAGMSG me\r\n");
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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 005 me CHANTYPES=# CASEMAPPING=ascii :are supported\r\n");
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        while client.poll_event().is_some() {}
        client
    }

    /// One bodiless TAGMSG carrying a base64 JSON tag, with any extra tags in front of it.
    fn tagged(extra: &str, tag: &str, json: &str, from: &str) -> alloc::vec::Vec<u8> {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::STANDARD.encode(json);
        alloc::format!("@{extra}{tag}={payload} :{from} TAGMSG me\r\n").into_bytes()
    }

    #[test]
    fn a_discovery_batch_fills_the_registry_without_filling_the_conversation() {
        let mut client = joined();
        client.handle_bytes(b":s BATCH +b obby.world/channel-bots\r\n");
        client.handle_bytes(&tagged(
            "batch=b;",
            "obby.world/bot-info",
            r#"{"event":"add","bot_id":"b1","nick":"WeatherBot","from_config":false,"commands":[{"name":"forecast"},{"name":"identify"}]}"#,
            "s",
        ));
        client.handle_bytes(b":s BATCH -b\r\n");

        let bot = client.bots().get("weatherbot").expect("the bot");
        assert_eq!(bot.nick, "WeatherBot");
        assert_eq!(bot.id.as_deref(), Some("b1"));
        assert_eq!(
            bot.commands.len(),
            1,
            "a bot that registered itself must not shadow a privileged name"
        );
        assert_eq!(bot.commands[0].name, "forecast");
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
        client.handle_bytes(&tagged(
            "",
            "obby.world/bot-info",
            r#"{"event":"add","nick":"weatherbot"}"#,
            "s",
        ));
        client.handle_bytes(&tagged(
            "",
            "obby.world/bot-info",
            r#"{"event":"remove","nick":"weatherbot"}"#,
            "s",
        ));
        assert!(client.bots().is_empty());
    }

    #[test]
    fn a_command_list_from_a_nick_we_were_never_told_about_is_refused() {
        let mut client = joined();
        client.handle_bytes(&tagged(
            "",
            "+draft/bot-cmds",
            r#"{"commands":[{"name":"forecast"}]}"#,
            "stranger!u@h",
        ));
        assert!(
            client.bots().is_empty(),
            "anyone could otherwise put entries in the command menu"
        );
    }

    #[test]
    fn a_command_list_from_an_announced_bot_is_kept() {
        let mut client = joined();
        client.handle_bytes(&tagged(
            "",
            "obby.world/bot-info",
            r#"{"event":"add","nick":"weatherbot","from_config":true}"#,
            "s",
        ));
        client.handle_bytes(&tagged(
            "",
            "+draft/bot-cmds",
            r#"{"prefix":"/","commands":[{"name":"identify"}]}"#,
            "WeatherBot!u@bot.obby.world",
        ));
        let bot = client.bots().get("weatherbot").expect("the bot");
        assert_eq!(
            bot.commands.len(),
            1,
            "a bot an operator configured may claim a privileged name"
        );
    }

    #[test]
    fn an_announcement_we_cannot_read_is_counted_rather_than_shown() {
        let mut client = joined();
        client.handle_bytes(b"@obby.world/bot-info=not-base64-$$$ :s TAGMSG me\r\n");
        assert!(client.bots().is_empty());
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
        client.handle_connected(true);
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

    #[test]
    fn a_renamed_channel_keeps_the_key_a_reconnect_needs() {
        let mut client = Client::new(Config::new("me"));
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.join("#obby", Some("hunter2".into()));
        client.handle_bytes(b":me!u@h JOIN #obby\r\n");
        while client.poll_transmit().is_some() {}

        client.handle_bytes(b":s RENAME #obby #obby-world :spring clean\r\n");
        client.handle_disconnected();
        client.handle_connected(true);
        // the rejoin rides on registration finishing, not on the socket coming up
        client.handle_bytes(b":s 001 me :Welcome\r\n");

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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        client.handle_bytes(b":s 311 me alice ident host.example * :Alice\r\n");
        client.handle_bytes(b":s 318 me alice :End of /WHOIS\r\n");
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
        client.handle_bytes(b":s 001 me :Welcome\r\n");
        for index in 0..500 {
            let line = alloc::format!(":s 311 me nick{index} ident host * :Someone\r\n");
            client.handle_bytes(line.as_bytes());
        }

        assert!(
            client.model().whois_records().count() <= 64,
            "the model holds what a host asked for, not what a server volunteered"
        );
    }
}
