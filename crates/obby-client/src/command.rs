//! What a host asks the connection to do.
//!
//! One enum rather than a method per action, because this is the half of the API that crosses into
//! C, WASM, Python and Dart, and a single tagged value binds far more cheaply than a wide surface.

use alloc::collections::BTreeMap;
use alloc::string::String;

use crate::secret::Secret;

/// Read a `null` as if the field was left out.
#[cfg(feature = "serde")]
pub(crate) fn null_as_default<'de, D, T>(value: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    use serde::Deserialize as _;
    Option::deserialize(value).map(Option::unwrap_or_default)
}

/// Read what a message holds besides its text, and refuse a field we do not have. It can be a
/// misplaced or misspelled `encrypted_only`, and the text would leave in the open.
#[cfg(feature = "serde")]
fn known_options<'de, D: serde::Deserializer<'de>>(rest: D) -> Result<SendOptions, D::Error> {
    struct Rest;

    impl<'de> serde::de::Visitor<'de> for Rest {
        type Value = SendOptions;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("the options of a message")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<SendOptions, A::Error> {
            use serde::Deserialize as _;
            SendOptions::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    rest.deserialize_map(Rest)
}

/// Whether we are still composing a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum TypingState {
    /// Typing right now.
    Active,
    /// Stopped, with text still in the box.
    Paused,
    /// Stopped, with the box empty.
    Done,
}

impl TypingState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
        }
    }
}

/// How a message reads to the people who get it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum SendKind {
    /// Something said.
    #[default]
    Message,
    /// A notice, which by convention must never be auto-replied to.
    Notice,
    /// The third-person form, `CTCP ACTION`.
    Action,
}

/// Everything about a message besides where it goes and what it says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(optional_fields = nullable))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct SendOptions {
    /// How it reads.
    #[cfg_attr(feature = "ts", ts(as = "Option<SendKind>"))]
    #[cfg_attr(feature = "serde", serde(deserialize_with = "null_as_default"))]
    pub kind: SendKind,
    /// The id of the message it answers.
    pub reply_to: Option<String>,
    /// The channel a private message belongs to, which makes it a whisper there.
    pub context: Option<String>,
    /// Client tags to send with it. Every name starts with `+`.
    #[cfg_attr(feature = "ts", ts(as = "Option<BTreeMap<String, String>>"))]
    #[cfg_attr(feature = "serde", serde(deserialize_with = "null_as_default"))]
    pub tags: BTreeMap<String, String>,
    /// A file to somebody we encrypt with, after the host uploaded it. The text is its caption, and
    /// may be empty.
    #[cfg(feature = "e2ee")]
    pub file: Option<crate::e2ee::EncryptedFile>,
    /// Send it encrypted or not at all. In a chat that is not encrypted it ends in
    /// [`WithheldReason::NotEncrypted`](crate::WithheldReason::NotEncrypted), and in a build without
    /// encryption in [`SendFailure::Invalid`](crate::SendFailure::Invalid). Set it to send again what
    /// was written in an encrypted chat, which may be encrypted no longer.
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>"))]
    #[cfg_attr(feature = "serde", serde(deserialize_with = "null_as_default"))]
    pub encrypted_only: bool,
}

/// A place in the history of a chat: one message, or a moment.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
pub struct HistoryPoint {
    /// The id of the message, when it has one. Many servers give none.
    pub msgid: Option<String>,
    /// The time of the message, or the moment, in milliseconds since the Unix epoch. We ask the
    /// server by this. Next to an id it may be 0 when you do not know it, but then the server can
    /// leave out what others said in the same moment.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub time_ms: u64,
}

/// Which messages of a chat to ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum HistoryRange {
    /// The newest ones.
    Latest,
    /// The ones right before this place.
    Before {
        /// The place.
        at: HistoryPoint,
    },
    /// The ones right after this place.
    After {
        /// The place.
        at: HistoryPoint,
    },
    /// The ones on both sides of this place.
    Around {
        /// The place.
        at: HistoryPoint,
    },
    /// The ones between two places, starting at the first.
    Between {
        /// Where to start.
        from: HistoryPoint,
        /// Where to stop.
        to: HistoryPoint,
    },
}

/// Something to do on this connection.
///
/// One that has an id always ends in an event with that id. Any other that still waits its turn when
/// the connection goes is dropped without one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts", optional_fields = nullable))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum Command {
    /// Join a channel.
    Join {
        /// The channel to join.
        channel: String,
        /// Its key, when it has one.
        key: Option<Secret>,
    },
    /// Leave a channel.
    Part {
        /// The channel to leave.
        channel: String,
        /// Why, shown to the others in it.
        reason: Option<String>,
    },
    /// Say something, and hear how it ended under the id given here.
    ///
    /// It ends in exactly one [`Event::SendConfirmed`](crate::Event::SendConfirmed) or
    /// [`Event::SendFailed`](crate::Event::SendFailed). Text of any length and any number of lines
    /// goes out as one message where the server allows that, and as several where it does not.
    Send {
        /// The host's own id for this message.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// The channel or person to say it to.
        target: String,
        /// What to say.
        text: Secret,
        /// Everything else about it.
        #[cfg_attr(feature = "serde", serde(flatten, deserialize_with = "known_options"))]
        options: SendOptions,
    },
    /// Change our nick.
    SetNick {
        /// The nick to take.
        nick: String,
    },
    /// Set or clear a channel topic.
    SetTopic {
        /// Your own id for it, as in [`Command::Kick`].
        #[cfg_attr(feature = "ts", ts(optional = nullable, type = "number | null"))]
        id: Option<u64>,
        /// The channel.
        channel: String,
        /// The new topic, or nothing to clear it.
        topic: Option<String>,
    },
    /// Mark ourselves away, or come back.
    SetAway {
        /// The away message, or nothing to come back.
        message: Option<String>,
    },
    /// Say we are typing, so others can show it.
    SetTyping {
        /// Who we are typing to.
        target: String,
        /// How far along we are.
        state: TypingState,
    },
    /// React to a message with an emoji.
    AddReaction {
        /// The channel or person the message is in.
        target: String,
        /// The message reacted to.
        msgid: String,
        /// The emoji.
        emoji: String,
    },
    /// Take a reaction back.
    RemoveReaction {
        /// The channel or person the message is in.
        target: String,
        /// The message.
        msgid: String,
        /// The emoji to remove.
        emoji: String,
    },
    /// Ask the server to delete a message.
    RedactMessage {
        /// Where the message is.
        target: String,
        /// The message to delete.
        msgid: String,
        /// Why, when the server wants a reason.
        reason: Option<String>,
    },
    /// Tell the server how far we have read.
    MarkRead {
        /// The channel or person.
        target: String,
        /// The last message read, in milliseconds since the Unix epoch. The engine writes the
        /// `server-time` the wire wants.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        at_ms: u64,
    },
    /// Ask for a page of history.
    ///
    /// It ends in exactly one [`Event::HistoryPage`](crate::Event::HistoryPage) or
    /// [`Event::HistoryFailed`](crate::Event::HistoryFailed) with the id given here.
    History {
        /// The host's own id for this request.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// The channel or person.
        target: String,
        /// Which messages.
        range: HistoryRange,
        /// How many to ask for. A server may state a lower limit, and then we ask for that many. We
        /// ask for more when that many were said in the moment you ask from.
        limit: u16,
    },
    /// Remove someone from a channel.
    Kick {
        /// Your own id for it, to hear how it ends in exactly one
        /// [`Event::SendConfirmed`](crate::Event::SendConfirmed) or
        /// [`Event::SendFailed`](crate::Event::SendFailed), also when we do not send it. Messages
        /// and commands share their ids. Give every command one, or the refusal of a command that
        /// has none can end the next.
        #[cfg_attr(feature = "ts", ts(optional = nullable, type = "number | null"))]
        id: Option<u64>,
        /// The channel.
        channel: String,
        /// Who.
        nick: String,
        /// Why, shown to everyone in it.
        reason: Option<String>,
    },
    /// Change the modes of a channel, or our own.
    SetMode {
        /// Your own id for it, as in [`Command::Kick`].
        #[cfg_attr(feature = "ts", ts(optional = nullable, type = "number | null"))]
        id: Option<u64>,
        /// The channel, or our nick.
        target: String,
        /// The letters with their signs, such as `+o` or `+b-l`.
        modes: String,
        /// What the letters take, in the same order.
        args: alloc::vec::Vec<String>,
    },
    /// Change one mode of a channel by its name, as an
    /// [`Event::NamedModesOffered`](crate::Event::NamedModesOffered) spells it.
    SetNamedMode {
        /// Your own id for it, as in [`Command::Kick`].
        #[cfg_attr(feature = "ts", ts(optional = nullable, type = "number | null"))]
        id: Option<u64>,
        /// The channel.
        channel: String,
        /// The name, such as `obsidianirc/nocolor`.
        name: String,
        /// True to set it, false to unset it.
        set: bool,
        /// What it takes, if anything.
        value: Option<String>,
    },
    /// Ask which modes a channel has. The answer is a
    /// [`ModelChange::ChannelModesChanged`](crate::ModelChange::ChannelModesChanged).
    RequestModes {
        /// The channel.
        channel: String,
    },
    /// Ask who is banned from a channel, or excepted from a ban or from needing an invitation.
    ///
    /// The answer is one [`Event::MasksListed`](crate::Event::MasksListed).
    ListMasks {
        /// The channel.
        channel: String,
        /// Which list: `b` for bans, `e` for exceptions, `I` for standing invitations.
        mode: char,
    },
    /// Ask for the channels of the network.
    ///
    /// The answer is one [`Event::ChannelsListed`](crate::Event::ChannelsListed), or an
    /// [`Event::ChannelListFailed`](crate::Event::ChannelListFailed). Wait for it before asking again,
    /// because a second request makes some servers cut the first one short.
    ListChannels {
        /// Which ones, in the forms the `ELIST` token offers, such as `>10` or `*obby*`. Empty for
        /// all of them.
        filters: alloc::vec::Vec<String>,
    },
    /// Invite someone to a channel.
    Invite {
        /// Your own id for it, as in [`Command::Kick`].
        #[cfg_attr(feature = "ts", ts(optional = nullable, type = "number | null"))]
        id: Option<u64>,
        /// Who.
        nick: String,
        /// The channel.
        channel: String,
    },
    /// Change our real name.
    SetRealname {
        /// The new one.
        realname: String,
    },
    /// Ask for everything these people and channels say about themselves.
    ///
    /// We ask as fast as the server lets us, so a host asks for the ones it shows. Each answer is a
    /// [`ModelChange::MetadataChanged`](crate::ModelChange::MetadataChanged).
    FetchMetadata {
        /// The nicks and channels.
        targets: alloc::vec::Vec<String>,
    },
    /// Set one metadata key of ours or of a channel, or clear it.
    SetMetadata {
        /// The channel, or nothing for ourselves.
        target: Option<String>,
        /// The key, such as `display-name`, `color` or `avatar`.
        key: String,
        /// The value, or nothing to clear the key.
        value: Option<String>,
    },
    /// Ask to be told when these metadata keys change on anyone we can see.
    SubscribeMetadata {
        /// The keys to watch.
        keys: alloc::vec::Vec<String>,
    },
    /// Ask the server everything it will say about someone.
    ///
    /// It arrives as one [`ModelChange::WhoisReceived`](crate::ModelChange::WhoisReceived) when the
    /// reply finishes, also when nobody has this nick.
    Whois {
        /// Who to ask about.
        nick: String,
    },
    /// Rename a channel, keeping everyone in it and everything said in it.
    RenameChannel {
        /// The channel as it is called now.
        channel: String,
        /// What to call it.
        new_name: String,
        /// Why, shown to the others in it.
        reason: Option<String>,
    },
    /// Make an invitation link to a channel, or to the network when no channel is named.
    CreateInviteLink {
        /// The channel it joins, or nothing to invite to the network.
        channel: Option<String>,
        /// What it is for.
        description: Option<String>,
    },
    /// Ask for the invitation links we have made.
    ListInviteLinks,
    /// Withdraw an invitation link.
    DeleteInviteLink {
        /// Which one, from [`Command::ListInviteLinks`].
        share_id: String,
    },
    /// Redeem an invitation code. Only before registering, which is the point of it.
    RedeemInviteCode {
        /// The code, which is the share id of the link that carried it.
        code: String,
    },
    /// Approve, stop or delete a bot. Only an operator can.
    ///
    /// It ends in an [`Event::SendConfirmed`](crate::Event::SendConfirmed), after an
    /// [`Event::BotsChanged`](crate::Event::BotsChanged) that says what the bot is now, and in an
    /// [`Event::SendFailed`](crate::Event::SendFailed) with what the server says when it refuses.
    #[cfg(feature = "obby")]
    ManageBot {
        /// Your own id for it, as in [`Command::Send`].
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// The bot.
        nick: String,
        /// What to do with it.
        change: crate::BotChange,
    },
    /// Run a command that a bot in this chat offers.
    ///
    /// The bot answers with a message, which says what it answers in
    /// [`ChatMessage::invoked_by`](crate::ChatMessage::invoked_by).
    #[cfg(feature = "obby")]
    RunBotCommand {
        /// The channel, or the bot in a private chat with it.
        target: String,
        /// Which bot. Without one, the first of [`ClientState::bots`](crate::ClientState::bots) that is in the
        /// chat and offers the command runs it, unless the server has a command by that name.
        bot: Option<String>,
        /// The command, without its leading slash.
        name: String,
        /// What the user typed for each option, by its name.
        options: BTreeMap<String, Secret>,
        /// Keep it between us and the bot in a channel. A command with a password always is, and so
        /// is one that the bot takes in private only.
        private: bool,
    },
    /// Mint a bearer token for one of the network's services, such as its file host. The answer is an
    /// [`Event::AuthToken`](crate::Event::AuthToken).
    #[cfg(feature = "obby")]
    GenerateToken {
        /// Which service the token is for, such as `FILEHOST`.
        service: String,
    },
    /// Ask the server to push to this address what we miss. The answer is an
    /// [`Event::PushRegistered`](crate::Event::PushRegistered), or an
    /// [`Event::ServerReply`](crate::Event::ServerReply) about `WEBPUSH`.
    #[cfg(feature = "obby")]
    RegisterPush {
        /// Where to push to, as the platform gave it.
        endpoint: String,
        /// The public key of the subscription, in base64url.
        p256dh: String,
        /// The shared key of the subscription, in base64url.
        auth: Secret,
    },
    /// Ask the server to push nothing more to this address. The answer is an
    /// [`Event::PushUnregistered`](crate::Event::PushUnregistered).
    #[cfg(feature = "obby")]
    UnregisterPush {
        /// The address it was registered with.
        endpoint: String,
    },
    /// Watch these nicks, so the server says when they come and go.
    WatchNicks {
        /// The nicks to watch.
        nicks: alloc::vec::Vec<String>,
    },
    /// Stop watching these nicks.
    UnwatchNicks {
        /// The nicks to stop watching.
        nicks: alloc::vec::Vec<String>,
    },
    /// Let go of a private conversation, with its messages. It sends nothing, and
    /// [`ModelChange::ConversationForgotten`](crate::ModelChange::ConversationForgotten) says that it
    /// is gone. A new message brings a new conversation, and so does a page of history you ask for
    /// after this. A change of their nick, or old messages the server repeats, do not. This holds as
    /// long as this client lives, and what you store says nothing about it.
    ///
    /// While a message is there that the reader did not see, this does nothing.
    ///
    /// A message to them that has no answer yet still goes out and ends in its
    /// [`Event::SendConfirmed`](crate::Event::SendConfirmed) or
    /// [`Event::SendFailed`](crate::Event::SendFailed), and leaves no message in the model.
    ///
    /// Encryption goes on as it was. While there is something to show or to decide about it, such as
    /// an offer or a changed key, they stay in `targets`, without messages.
    ///
    /// We remember this until your program ends. After a restart a page of history can bring the
    /// conversation back, so store the nick with the time of `newest`, and let go of it again when it
    /// comes back with nothing later.
    ForgetConversation {
        /// The other person.
        nick: String,
        /// The newest message the reader saw, as in [`TargetSummary::newest`](crate::TargetSummary::newest),
        /// or nothing for a conversation that has none.
        // a host that leaves it out hears of it, since nothing would ever go without it
        #[cfg_attr(feature = "serde", serde(deserialize_with = "Option::deserialize"))]
        #[cfg_attr(feature = "ts", ts(optional = false))]
        newest: Option<crate::MessageKey>,
    },
    /// Take in one line that a web push brought, before we connect or at any other time. It changes
    /// nothing we send, except that we also ask about a chat that begins with it: what else was said
    /// there, and how far we read a private one. [`restore`](crate::Client::restore) the chats first,
    /// and set the highlights and the ignored people, or the counts are wrong.
    ///
    /// - A message arrives in [`ModelChange::MessageAdded`](crate::ModelChange::MessageAdded) with
    ///   `pushed` set, behind an [`Event::HistoryGap`](crate::Event::HistoryGap) when we may have
    ///   missed something before it. No event means that there is nothing new, so show nothing.
    /// - The server can cut the text of a push. Its own copy replaces ours later, in a
    ///   [`ModelChange::MessageReplaced`](crate::ModelChange::MessageReplaced).
    /// - An encrypted message arrives as [`Unreadable`](crate::MessageEncryption::Unreadable) with no
    ///   text, also with the keys loaded, because the session that opens it ends with the connection.
    ///   The text comes with the server's copy, when that can be opened. A long one can be several
    ///   pushes, and one that comes after the server's copy is announced and counted once more.
    /// - `MARKREAD` arrives in
    ///   [`ModelChange::ReadMarkerMoved`](crate::ModelChange::ReadMarkerMoved), because we read the
    ///   chat elsewhere. It also comes for a person we hold no conversation with, so take away what
    ///   you show of them up to that time. The counts are of the messages we hold.
    /// - `INVITE` arrives in [`Event::Invited`](crate::Event::Invited) unless we are connected, since
    ///   the server says it there too.
    ///
    /// We drop every other line, one that is broken or too long, one about a channel we are not in,
    /// a message without a `time` that can be true and one that is older than what we hold.
    ReadPushed {
        /// The line, as the push held it once decrypted.
        line: Secret,
    },
    /// Take these as the words of the reader, in place of the ones before. A message with one of them
    /// mentions us, as one with our nick does. It holds for messages that come from now on, over
    /// reconnects too, and sends nothing.
    SetHighlights {
        /// The words. One can have spaces in it, and stands alone in a message, whatever the case.
        words: alloc::vec::Vec<String>,
    },
    /// Ignore the people these masks match, and nobody else. Their messages still arrive, with
    /// `ignored` set, and count neither as unread nor as a mention. We mark the messages we hold
    /// again, and say which counts that changed with
    /// [`ModelChange::ReadMarkerMoved`](crate::ModelChange::ReadMarkerMoved). It holds over reconnects
    /// too, and sends nothing.
    SetIgnored {
        /// Masks such as `*!*@spam.example`, with `*` for any text and `?` for any one character. A
        /// nick alone is everybody who uses it.
        masks: alloc::vec::Vec<String>,
    },
    /// Send a voice signalling frame. [`VoiceSignal::Join`](crate::VoiceSignal::Join) starts a call and
    /// [`VoiceSignal::Leave`](crate::VoiceSignal::Leave) ends it.
    ///
    /// Wait for [`ModelChange::ChannelJoined`](crate::ModelChange::ChannelJoined) before joining the call in a
    /// channel, after a reconnect too: the model lists the channels we had while the server still
    /// has to let us back in.
    ///
    /// We drop a frame for a call we are not in, because the call may have ended before the host
    /// heard about it.
    ///
    /// We keep one offer in flight at a time and settle it when both sides offer at once. The host
    /// owns the peer connection, and has to:
    ///
    /// - Handle the events of a call one at a time, finishing the work of each before the next.
    /// - Build a new peer connection on [`VoiceSignal::Joined`](crate::VoiceSignal::Joined), with the TURN
    ///   servers it carries. Which of them to trust is the host's decision, since every relay it
    ///   connects to learns the user's address: compare each with the domain of the IRC server, and
    ///   ask the person about any other.
    /// - On [`Event::CallOfferNeeded`](crate::Event::CallOfferNeeded) and on
    ///   [`VoiceSignal::Offer`](crate::VoiceSignal::Offer), first roll back a local offer that has no answer.
    ///   A [`VoiceSignal::Error`](crate::VoiceSignal::Error) alone says nothing about the offer, since any
    ///   request can cause one.
    /// - Create and send an offer when [`Event::CallOfferNeeded`](crate::Event::CallOfferNeeded)
    ///   arrives, and at no other time. The first one arrives with the call, and
    ///   [`Command::RequestCallOffer`] asks for another.
    /// - On [`VoiceSignal::Offer`](crate::VoiceSignal::Offer), apply it, create an answer and send that.
    /// - Send [`VoiceSignal::Leave`](crate::VoiceSignal::Leave) when it cannot create an offer or an answer,
    ///   because the call waits for one.
    /// - Close the peer connection on [`Event::CallEnded`](crate::Event::CallEnded).
    #[cfg(feature = "voice")]
    SendVoiceSignal {
        /// The channel to signal in.
        channel: String,
        /// The frame. The engine encodes it as the JSON that travels in the tag, in as many lines
        /// as it takes.
        signal: crate::voice::VoiceSignal,
    },
    /// Ask for a new offer once the call can take one, because our tracks changed.
    /// [`Event::CallOfferNeeded`](crate::Event::CallOfferNeeded) says when to make it.
    #[cfg(feature = "voice")]
    RequestCallOffer {
        /// The channel the call is in.
        channel: String,
    },
    /// Answer what a login asked for, such as a one-time code.
    AnswerLogin {
        /// The answer.
        answer: crate::LoginAnswer,
    },
    /// Log in as an operator of the server.
    ///
    /// It ends in an [`Event::SendConfirmed`](crate::Event::SendConfirmed) once you are one, and in an
    /// [`Event::SendFailed`](crate::Event::SendFailed) with what the server says when it refuses. Over
    /// a link that is not encrypted, also one to this computer, it ends in
    /// [`SendFailure::InsecureLink`](crate::SendFailure::InsecureLink) and the password stays here,
    /// unless you set [`Config::allow_insecure_login`](crate::Config::allow_insecure_login).
    LogInAsOperator {
        /// Your own id for it, as in [`Command::Send`].
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        id: u64,
        /// The name of the operator, which is one word.
        name: String,
        /// Their password.
        password: Secret,
    },
    /// Register an account.
    ///
    /// The answer is an [`Event::Account`](crate::Event::Account), or an
    /// [`Event::ServerReply`](crate::Event::ServerReply) that says what is wrong with a value. With
    /// [`Config::register`](crate::Config::register) the same happens before the server lets us in.
    Register {
        /// The new account.
        registration: crate::Registration,
    },
    /// Give the server the code it sent for a new account.
    ///
    /// It needs a connection. When the link went down while the person read their mail, call
    /// [`Client::reconnect_now`](crate::Client::reconnect_now) first and send this once
    /// [`AccountUpdate::VerificationRequired`](crate::AccountUpdate::VerificationRequired) or
    /// [`Event::Registered`](crate::Event::Registered) arrives.
    Verify {
        /// The account.
        account: String,
        /// The code.
        code: Secret,
    },
    /// Ask the server to send a recovery code to the account's address.
    RequestRecovery {
        /// The account.
        account: String,
    },
    /// Give the server the recovery code, after which [`Command::SetPassword`] works.
    ConfirmRecovery {
        /// The account.
        account: String,
        /// The code.
        code: Secret,
    },
    /// Change the password of the account we are logged in to, or have just recovered.
    SetPassword {
        /// The new password.
        password: Secret,
    },
    /// Look at or change the account's second factors. The answers are
    /// [`Event::TwoFactor`](crate::Event::TwoFactor).
    ManageTwoFactor {
        /// What to do.
        request: crate::TwoFactorRequest,
    },
    /// Choose whether the server keeps us online while no client is connected. The answer is an
    /// [`Event::PersistenceChanged`](crate::Event::PersistenceChanged), which also comes after each
    /// login.
    SetPersistence {
        /// The choice.
        setting: crate::Persistence,
    },
    /// Look at or change the networks of a bouncer.
    ///
    /// Each one arrives as an [`Event::BouncerNetworkChanged`](crate::Event::BouncerNetworkChanged),
    /// after connecting too when the bouncer tells us about changes.
    ManageBouncer {
        /// What to do.
        request: crate::BouncerRequest,
    },
    /// Leave the network.
    Quit {
        /// Why.
        reason: Option<String>,
    },
    /// Carry out what the user decided about encrypting a private chat.
    #[cfg(feature = "e2ee")]
    Encryption {
        /// The other person.
        nick: String,
        /// What the user decided.
        action: crate::e2ee::EncryptionAction,
    },
    /// Make a new encryption identity, after the user agreed. Everyone we know sees a changed key.
    ///
    /// After [`Event::KeysRejected`](crate::Event::KeysRejected) the engine no longer knows who the
    /// user encrypted with, so from here on every chat it does not know is unencrypted and takes
    /// plain text. Tell the user before you send this.
    #[cfg(feature = "e2ee")]
    ResetEncryptionIdentity,
    /// Send a line we do not model. The escape hatch, so a host is never stuck waiting for us.
    ///
    /// A line that holds a line break or no command is refused with
    /// [`Event::LineRefused`](crate::Event::LineRefused).
    ///
    /// To somebody whose chat is encrypted, the text of a `PRIVMSG` goes out encrypted. The text of
    /// a `NOTICE`, `CPRIVMSG`, `CNOTICE` or `MEMO SEND` and a multiline `BATCH` come back in an
    /// [`Event::MessageWithheld`](crate::Event::MessageWithheld), and a `REDACT` goes out without
    /// its reason. The server reads everything else, such as the tags of a `TAGMSG` and the text of
    /// any other command.
    SendRawLine {
        /// The line, without its terminator.
        line: Secret,
    },
}
