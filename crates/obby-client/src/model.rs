//! The client model.
//!
//! Everything the connection knows: who we are, the channels we are in and who is in them, the
//! private conversations, and the messages. An app renders this and keeps no second copy.

use alloc::collections::{BTreeMap, BTreeSet, btree_map};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::ops::Bound;
use obby_proto::{CaseFolded, Casemapping, Prefix};

use crate::attention::Attention;
use crate::session::MessageEdit;

mod unread;

pub(crate) use unread::Chat;
pub use unread::ReadMarker;

/// How many messages one channel or conversation keeps before the oldest are dropped.
///
/// The cap applies the same way to live traffic and to history backfill. The reference client trims
/// only when merging history, so how much scrollback a channel holds depends on whether it ever ran
/// a history request.
///
/// It is a short tail, because the host's own store is where a user scrolls back to.
pub const DEFAULT_RETENTION: usize = 500;

/// How many `WHOIS` records the model holds at once.
///
/// A host looks someone up, reads the card and moves on, so a handful are live at any moment. The
/// ceiling exists because the numerics that fill them name whatever nick the server chooses.
const MAX_WHOIS_RECORDS: usize = 64;

/// How long it can take from when a server has a message of ours until we know: once to miss the
/// answer, and once more to miss the answer to our `PING`.
const LONGEST_SEND_MS: u64 = 2 * crate::timer::ANSWER_TIMEOUT_MS;

/// How many different emoji one message holds, and how many people behind each. Later ones are
/// dropped, because anyone in a channel can react as often as the server lets them.
const MAX_EMOJI: usize = 64;
const MAX_REACTORS: usize = 256;

/// How much of everything else we hold. A server and the people on it name all of these, so without
/// a ceiling they decide how much memory we use.
pub(crate) const MAX_CHANNELS: usize = 1_000;
pub(crate) const MAX_CONVERSATIONS: usize = 1_000;
pub(crate) const MAX_MODES: usize = 128;
const MAX_PEOPLE: usize = 50_000;
/// How many people we share nothing with we hold at least before we forget them.
const MAX_STRANGERS: usize = 1_000;
const MAX_MEMBERS: usize = 20_000;
const MAX_TYPING: usize = 100;
const MAX_METADATA: usize = 64;

/// Set a metadata key, or drop it when it has no value. False when we hold too many to add one.
pub(crate) fn set_metadata(
    held: &mut BTreeMap<String, String>,
    key: &str,
    value: Option<&str>,
) -> bool {
    let Some(value) = value else {
        held.remove(key);
        return true;
    };
    insert_within(held, MAX_METADATA, key.to_string(), value.to_string())
}

/// Insert, unless the map is full and does not have the key yet.
pub(crate) fn insert_within<K: Ord, V>(
    map: &mut BTreeMap<K, V>,
    limit: usize,
    key: K,
    value: V,
) -> bool {
    let fits = map.len() < limit || map.contains_key(&key);
    if fits {
        map.insert(key, value);
    }
    fits
}

/// The longest reaction we take for an emoji.
pub(crate) const MAX_EMOJI_BYTES: usize = 64;

/// Where a message is ordered and how it is found again.
///
/// Ordering is by the server's timestamp, with a monotonic sequence number breaking ties. A tie
/// broken by arrival order alone is what the reference client relies on, and it only holds there
/// because of an incidental property of the sort it uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct MessageKey {
    /// Milliseconds since the epoch, from `server-time` when the server sent one.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub time_ms: u64,
    /// Assigned in arrival order, unique for the life of the connection.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub seq: u64,
}

/// What kind of thing happened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum MessageKind {
    /// An ordinary message.
    Privmsg,
    /// A notice, which by convention a client must not auto-reply to.
    Notice,
    /// A CTCP, carrying the command that was requested.
    Ctcp {
        /// The CTCP command, uppercased, such as `ACTION`.
        command: String,
    },
    /// Someone joined.
    Join {
        /// True when they came back because two servers found each other again.
        #[cfg_attr(feature = "serde", serde(default))]
        netjoin: bool,
    },
    /// Someone left the channel.
    Part,
    /// Someone left the network.
    Quit {
        /// True when two servers lost each other, which takes everybody on the other side away at
        /// once.
        #[cfg_attr(feature = "serde", serde(default))]
        netsplit: bool,
    },
    /// Someone was removed by an operator.
    Kick {
        /// Who was removed.
        target: String,
    },
    /// Someone changed nick.
    Nick {
        /// What they changed it to.
        new_nick: String,
    },
    /// The topic changed.
    Topic,
    /// Modes changed.
    Mode,
}

impl MessageKind {
    /// True when both tell of the same thing. History can leave out that a quit was part of a
    /// netsplit.
    fn is_same_event(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Join { .. }, Self::Join { .. }) | (Self::Quit { .. }, Self::Quit { .. }) => true,
            _ => self == other,
        }
    }
}

/// What encryption has to do with a message in a private chat.
#[cfg(feature = "e2ee")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum MessageEncryption {
    /// It travelled encrypted, and this is the text it held.
    Encrypted,
    /// It travelled encrypted and carries a file. The text is the caption.
    File {
        /// Where the file is and what opens it.
        file: crate::e2ee::EncryptedFile,
    },
    /// It is encrypted and we hold no key that opens it, so the text is empty.
    Unreadable,
    /// It arrived as plain text in a chat the user encrypts, or beside a frame that says it is
    /// encrypted.
    Unprotected,
}

#[cfg(feature = "e2ee")]
impl MessageEncryption {
    /// Whether the text came out of an encrypted message, so nothing may repeat it in the clear.
    pub(crate) fn hides_text(&self) -> bool {
        matches!(self, Self::Encrypted | Self::File { .. })
    }
}

/// One message, as the model holds it.
///
/// A host may store one as JSON for years, so a field that joins this struct needs a default for
/// the messages that were stored without it.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct ChatMessage {
    /// Where it sits in the log.
    pub key: MessageKey,
    /// The network-unique id, when the server assigned one.
    pub msgid: Option<String>,
    /// Who sent it, as they spell their own nick.
    pub sender: String,
    /// What kind of event it is.
    pub kind: MessageKind,
    /// The body, empty for events that have none.
    pub text: String,
    /// The account the sender was logged in as, from `account-tag`.
    pub account: Option<String>,
    /// The username of the sender, when the line carried one. Like the host, it is missing on our
    /// own message where the server does not echo it.
    pub username: Option<String>,
    /// The host the sender connected from, when the line carried one.
    pub host: Option<String>,
    /// The channel a private message was sent in, when it is a whisper there rather than part of a
    /// conversation.
    pub context: Option<String>,
    /// Who saw it, when that is not everybody in the chat: the nick a whisper was sent to, or
    /// `@#channel` for the operators of a channel.
    pub recipient: Option<String>,
    /// True when it names us, has one of the words of
    /// [`Command::SetHighlights`](crate::Command::SetHighlights) or replies to something we said.
    /// Never true of our own messages.
    pub mentions_me: bool,
    /// True when the masks of [`Command::SetIgnored`](crate::Command::SetIgnored) match who wrote it.
    /// It counts neither as unread nor as a mention then.
    #[cfg_attr(feature = "serde", serde(default))]
    pub ignored: bool,
    /// True while only [`Command::ReadPushed`](crate::Command::ReadPushed) brought it. The server can
    /// have cut its text, and we may have missed what came before it. Its own copy replaces it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub pushed: bool,
    /// The tags it carried that have no field of their own, bounded in number and size.
    pub tags: BTreeMap<String, String>,
    /// True when this arrived inside a history batch rather than live.
    pub historical: bool,
    /// True when this is our own message coming back through `echo-message`.
    pub own: bool,
    /// The message this one replies to, from the `+reply` tag.
    ///
    /// The server is inconsistent about the spelling and sends `+reply` from one module and
    /// `+draft/reply` from another, so both are accepted on the way in.
    pub reply_to: Option<String>,
    /// Reactions, keyed by the emoji, holding who reacted.
    pub reactions: BTreeMap<String, Vec<String>>,
    /// The bot command this message says it answers. Nobody verifies who invoked it.
    #[cfg(feature = "obby")]
    pub invoked_by: Option<crate::extensions::BotInvocation>,
    /// A preview of the first link in this message, when the server built one.
    #[cfg(feature = "obby")]
    pub link_preview: Option<crate::extensions::LinkPreview>,
    /// What encryption had to do with it, or nothing in a chat that is not encrypted.
    #[cfg(feature = "e2ee")]
    pub encryption: Option<MessageEncryption>,
    /// Who deleted the message and why, once someone did. The original is kept, because throwing it
    /// away leaves no way to show who deleted what.
    pub redacted: Option<Redaction>,
}

/// How a message was deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Redaction {
    /// Who deleted it.
    pub by: String,
    /// Why, when they said.
    pub reason: Option<String>,
}

/// Printing a message leaves out a text that travelled encrypted, so no log holds it.
impl fmt::Debug for ChatMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            key,
            msgid,
            sender,
            kind,
            text,
            account,
            username,
            host,
            context,
            recipient,
            mentions_me,
            ignored,
            pushed,
            tags,
            historical,
            own,
            reply_to,
            reactions,
            #[cfg(feature = "obby")]
            invoked_by,
            #[cfg(feature = "obby")]
            link_preview,
            #[cfg(feature = "e2ee")]
            encryption,
            redacted,
        } = self;
        #[cfg(feature = "e2ee")]
        let text = match encryption {
            Some(encryption) if encryption.hides_text() => "<redacted>",
            _ => text,
        };
        let mut printed = f.debug_struct("ChatMessage");
        printed
            .field("key", key)
            .field("msgid", msgid)
            .field("sender", sender)
            .field("kind", kind)
            .field("text", &text)
            .field("account", account)
            .field("username", username)
            .field("host", host)
            .field("context", context)
            .field("recipient", recipient)
            .field("mentions_me", mentions_me)
            .field("ignored", ignored)
            .field("pushed", pushed)
            .field("tags", tags)
            .field("historical", historical)
            .field("own", own)
            .field("reply_to", reply_to)
            .field("reactions", reactions);
        #[cfg(feature = "obby")]
        printed
            .field("invoked_by", invoked_by)
            .field("link_preview", link_preview);
        #[cfg(feature = "e2ee")]
        printed.field("encryption", encryption);
        printed.field("redacted", redacted).finish()
    }
}

impl ChatMessage {
    /// A message with only what every kind carries.
    pub fn new(key: MessageKey, sender: impl Into<String>, kind: MessageKind) -> Self {
        Self {
            key,
            msgid: None,
            sender: sender.into(),
            kind,
            text: String::new(),
            account: None,
            username: None,
            host: None,
            context: None,
            recipient: None,
            mentions_me: false,
            ignored: false,
            pushed: false,
            tags: BTreeMap::new(),
            historical: false,
            own: false,
            reply_to: None,
            reactions: BTreeMap::new(),
            #[cfg(feature = "obby")]
            invoked_by: None,
            #[cfg(feature = "obby")]
            link_preview: None,
            #[cfg(feature = "e2ee")]
            encryption: None,
            redacted: None,
        }
    }

    /// True for something a person said, which is what an unread count counts.
    pub fn is_said(&self) -> bool {
        if is_server(&self.sender) {
            return false;
        }
        match &self.kind {
            MessageKind::Privmsg | MessageKind::Notice => true,
            MessageKind::Ctcp { command } => command == "ACTION",
            _ => false,
        }
    }

    /// True unless this is a message of ours that the server may not have sent back, which then has
    /// the time of our own clock, or one that a push brought ahead of what came before it.
    pub(crate) fn is_heard(&self) -> bool {
        !self.pushed && (!self.own || self.msgid.is_some())
    }

    #[cfg(feature = "e2ee")]
    fn travelled_encrypted(&self) -> bool {
        !matches!(self.encryption, None | Some(MessageEncryption::Unprotected))
    }

    /// Record something that happened to this message, returning whether it changed anything.
    ///
    /// Two spellings of one nick are one person, so a reactor is compared under the server's
    /// casemapping.
    pub(crate) fn apply(&mut self, edit: &MessageEdit, casemapping: Casemapping) -> bool {
        match edit {
            MessageEdit::React { by, emoji, .. } => {
                if self.reactions.len() >= MAX_EMOJI && !self.reactions.contains_key(emoji) {
                    return false;
                }
                let reactors = self.reactions.entry(emoji.clone()).or_default();
                if reactors.len() >= MAX_REACTORS
                    || reactors.iter().any(|held| casemapping.eq(held, by))
                {
                    return false;
                }
                reactors.push(by.clone());
                true
            }
            MessageEdit::Unreact { by, emoji } => {
                let Some(reactors) = self.reactions.get_mut(emoji) else {
                    return false;
                };
                let held = reactors.len();
                reactors.retain(|reactor| !casemapping.eq(reactor, by));
                let changed = reactors.len() != held;
                if reactors.is_empty() {
                    self.reactions.remove(emoji);
                }
                changed
            }
            MessageEdit::Redact { by, reason } => {
                if self.redacted.is_some() {
                    return false;
                }
                self.redacted = Some(Redaction {
                    by: by.clone(),
                    reason: reason.clone(),
                });
                true
            }
            #[cfg(feature = "obby")]
            MessageEdit::Preview { preview } => {
                self.link_preview.replace(preview.clone()).as_ref() != Some(preview)
            }
        }
    }
}

/// True for the name of a server. It has a dot in it, and a nick never does.
pub(crate) fn is_server(name: &str) -> bool {
    name.contains('.')
}

/// True for the services of a network and the modules of a bouncer. People send them passwords.
pub(crate) fn is_service(nick: &str) -> bool {
    let nick = nick.to_ascii_lowercase();
    nick.starts_with('*') || nick.ends_with("serv") || ["q", "x", "global"].contains(&&*nick)
}

/// The messages of one channel or conversation, ordered and bounded.
#[derive(Debug, Clone)]
pub struct MessageLog {
    messages: BTreeMap<MessageKey, ChatMessage>,
    by_msgid: BTreeMap<String, MessageKey>,
    retention: usize,
    /// When the server last told us something here, or 0. A message of ours that it did not send
    /// back has the time of our own clock, so it does not count.
    heard_ms: u64,
    /// When we came here, or 0 while we cannot tell. What was said before that was never news to us.
    start_ms: u64,
    /// Set while we may have missed messages here.
    pub(crate) missed: Option<Missed>,
}

/// What we may have missed in a chat while we were away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Missed {
    pub(crate) after_ms: u64,
    /// We heard something later elsewhere before the link dropped, so we have all that was said here
    /// up to `after_ms`.
    pub(crate) is_sure: bool,
    /// The host knows that something is missing here.
    is_told: bool,
    /// The host heard of a gap here, on this connection or an earlier one, and none of its pages
    /// closed it.
    pub(crate) is_open: bool,
}

impl Default for MessageLog {
    fn default() -> Self {
        Self::with_retention(DEFAULT_RETENTION)
    }
}

impl MessageLog {
    /// An empty log holding at most this many messages.
    pub fn with_retention(retention: usize) -> Self {
        Self {
            messages: BTreeMap::new(),
            by_msgid: BTreeMap::new(),
            retention: retention.max(1),
            heard_ms: 0,
            start_ms: 0,
            missed: None,
        }
    }

    /// Say when we came here, when we do not know yet.
    fn starts(&mut self, at_ms: u64) {
        if self.start_ms == 0 {
            self.start_ms = at_ms;
        }
    }

    /// Say that we were here at this moment already.
    fn starts_by(&mut self, at_ms: u64) {
        self.starts(at_ms);
        if at_ms > 0 {
            self.start_ms = self.start_ms.min(at_ms);
        }
    }

    /// True for what somebody said after we came here. We may have missed it, so it is news.
    fn is_since_we_came(&self, message: &ChatMessage) -> bool {
        self.start_ms > 0 && message.key.time_ms > self.start_ms
    }

    /// When we last heard from this chat, remembering that we may have missed what came after.
    ///
    /// When an earlier drop left something missing we still start from there, because what we heard
    /// after it does not fill the hole. A message from after `horizon_ms` has a time that cannot be
    /// true, so we go by the others. We are sure of a chat we heard from before `sure_ms`.
    ///
    /// A push can come without the ones before it, so where we hold nothing else everything from the
    /// first of them on may be missing.
    pub(crate) fn missed_from(&mut self, horizon_ms: u64, sure_ms: u64) -> Option<u64> {
        let first_ms = self.first()?.key.time_ms;
        if self.iter().all(|message| message.pushed) {
            let held = self.missed.unwrap_or_default();
            let after_ms = self
                .missed
                .map_or(first_ms, |_| held.after_ms.min(first_ms));
            self.missed = Some(Missed {
                after_ms,
                is_sure: false,
                is_told: false,
                ..held
            });
            return Some(after_ms);
        }
        if self.heard_ms > horizon_ms {
            let theirs = self
                .iter()
                .filter(|message| !message.own && !message.pushed);
            let times = theirs.map(|message| message.key.time_ms);
            self.heard_ms = times
                .filter(|at_ms| *at_ms <= horizon_ms)
                .max()
                .unwrap_or(0);
        }
        // a push that came first says nothing about what we heard before it
        let held_ms = self.missed.map(|missed| missed.after_ms);
        let after_ms = held_ms.map_or(self.heard_ms, |held_ms| held_ms.min(self.heard_ms));
        self.missed = Some(Missed {
            after_ms,
            is_sure: (self.missed).map_or(after_ms < sure_ms, |missed| missed.is_sure),
            is_told: false,
            is_open: self.missed.is_some_and(|missed| missed.is_open),
        });
        self.starts(came_at(self.iter()));
        Some(after_ms)
    }

    /// Since when to ask what this person wrote, when somebody did after `since_ms`. Where we hold
    /// nothing from before that, everything since may be missing, whatever we heard later.
    pub(crate) fn asked_since(&mut self, since_ms: u64) -> u64 {
        let is_new = self
            .first()
            .is_none_or(|first| first.key.time_ms > since_ms);
        // the conversation began on this connection, so all of it is news
        if is_new && (self.missed.is_none() || self.iter().all(|message| message.pushed)) {
            self.starts_by(since_ms);
        }
        let Some(missed) = &mut self.missed else {
            return since_ms;
        };
        if is_new {
            missed.after_ms = missed.after_ms.min(since_ms);
        }
        missed.after_ms
    }

    /// What is missing in front of a message at this moment, unless the host knows. Our own clock
    /// can be behind, so a message that `is_heard` still needs the gap named after one that is not.
    pub(crate) fn gap_before(&mut self, before_ms: u64, is_heard: bool) -> Option<(u64, u64)> {
        let missed = self.missed.as_mut()?;
        if missed.is_told || before_ms < missed.after_ms {
            return None;
        }
        missed.is_told = is_heard;
        missed.is_open = true;
        Some((
            missed.after_ms,
            before_ms.max(missed.after_ms.saturating_add(1)),
        ))
    }

    /// Insert a message unless we already have it, returning whether it was new.
    ///
    /// A message with an id is deduplicated by that id. A replayed one without is compared against
    /// the messages sharing its exact timestamp, which is enough to catch a replay while staying
    /// bounded: an unbounded content scan would be the only alternative. Somebody can say the same
    /// thing twice in a moment, so a live one always counts.
    pub(crate) fn insert(&mut self, message: ChatMessage) -> bool {
        self.push(message).is_some()
    }

    /// Insert a message the way [`MessageLog::insert`] does, returning the ones that had to go for
    /// it, or `None` when we already had it.
    fn push(&mut self, message: ChatMessage) -> Option<Vec<ChatMessage>> {
        // the key of a private text opens once, so one we opened is never a replay
        #[cfg(feature = "e2ee")]
        let encryption = message.encryption.as_ref();
        #[cfg(feature = "e2ee")]
        let is_opened = encryption.is_some_and(MessageEncryption::hides_text);
        #[cfg(not(feature = "e2ee"))]
        let is_opened = false;
        let is_repeated = message.pushed || message.historical && !is_opened;
        let may_be_replay = message.msgid.is_some() || is_repeated;
        if may_be_replay && self.held(&message).is_some() {
            return None;
        }
        if message.is_heard() {
            self.heard_ms = self.heard_ms.max(message.key.time_ms);
        }
        if message.is_heard() && !message.historical {
            // `start_ms` can come from our own clock, which may be ahead of the server's
            self.start_ms = self.start_ms.min(message.key.time_ms.saturating_sub(1));
        }
        if let Some(msgid) = &message.msgid {
            self.by_msgid.insert(msgid.clone(), message.key);
        }
        self.messages.insert(message.key, message);
        Some(self.trim())
    }

    /// Drop the oldest messages past the retention limit, returning them.
    fn trim(&mut self) -> Vec<ChatMessage> {
        let mut dropped = Vec::new();
        while self.messages.len() > self.retention {
            let Some((_, oldest)) = self.messages.pop_first() else {
                break;
            };
            if let Some(msgid) = &oldest.msgid {
                self.by_msgid.remove(msgid);
            }
            dropped.push(oldest);
        }
        dropped
    }

    /// Take in the messages a host stored.
    pub(crate) fn restore(&mut self, messages: Vec<ChatMessage>) {
        // our own clock may have given a message of ours its time, whatever id it got since, but
        // the ones the server sent back have our username
        let heard = messages
            .iter()
            .filter(|message| !message.pushed && (!message.own || message.username.is_some()));
        let heard_ms = heard.map(|message| message.key.time_ms).max();
        self.starts(came_at(messages.iter()));
        for message in messages {
            self.push(message);
        }
        self.heard_ms = heard_ms.unwrap_or(0);
    }

    /// Take in every message of another log.
    pub(crate) fn absorb(&mut self, other: Self) {
        let heard_ms = self.heard_ms.max(other.heard_ms);
        for message in other.messages.into_values() {
            self.push(message);
        }
        self.heard_ms = heard_ms;
        self.starts(other.start_ms);
        let is_open = |missed: Option<Missed>| missed.is_some_and(|missed| missed.is_open);
        let is_open = is_open(self.missed) || is_open(other.missed);
        let missed = [self.missed, other.missed].into_iter().flatten().min();
        self.missed = missed.map(|missed| Missed { is_open, ..missed });
    }

    /// Our copy of a message from history, giving it the id it has on the server.
    ///
    /// Without an echo we file what we say ourselves, with the time of our own clock and no id. So
    /// our own message in history can only be known by what it says, and by not being from before we
    /// said it.
    pub(crate) fn recognise(&mut self, replayed: &ChatMessage) -> Option<&ChatMessage> {
        if let Some(msgid) = replayed.msgid.as_ref().filter(|_| replayed.own)
            && !self.contains(msgid)
            && let Some(key) = filed_by_us(self.iter(), replayed)
            && let Some(ours) = self.messages.get_mut(&key)
        {
            ours.msgid = Some(msgid.clone());
            self.by_msgid.insert(msgid.clone(), key);
        }
        self.held(replayed)
    }

    /// Put the server's own copy of a message in the place of the one a push brought, returning the
    /// key that one had. A time that only the push gave would hide what was said before it, so the
    /// message moves to where the server has it.
    fn confirm(
        &mut self,
        copy: &ChatMessage,
        is_channel: bool,
    ) -> Option<(MessageKey, &ChatMessage)> {
        let held = self.held(copy);
        #[cfg(feature = "e2ee")]
        let held = held.or_else(|| self.closed_copy(copy));
        let held = held.filter(|held| held.pushed && !copy.pushed)?;
        if is_channel && held.sender != copy.sender {
            return None;
        }
        #[cfg(feature = "e2ee")]
        if held.travelled_encrypted() && !copy.travelled_encrypted() {
            return None;
        }
        let was = held.key;
        let held = self.messages.remove(&was)?;
        let is_there = was.time_ms == copy.key.time_ms;
        let key = if is_there { was } else { copy.key };
        if let Some(msgid) = &copy.msgid {
            self.by_msgid.insert(msgid.clone(), key);
        }
        self.heard_ms = self.heard_ms.max(copy.key.time_ms);
        // the server pushes to who is there, so what came after this is news
        self.starts_by(copy.key.time_ms.saturating_sub(1));
        let copy = ChatMessage {
            key,
            historical: false,
            reactions: held.reactions,
            #[cfg(feature = "obby")]
            link_preview: held.link_preview,
            redacted: held.redacted,
            ..copy.clone()
        };
        Some((was, self.messages.entry(key).or_insert(copy)))
    }

    /// The row of a push for this encrypted message, when that push named no id. Its text says
    /// nothing, so we go by who wrote it and when.
    #[cfg(feature = "e2ee")]
    fn closed_copy(&self, copy: &ChatMessage) -> Option<&ChatMessage> {
        let is_it = |held: &&ChatMessage| {
            held.pushed
                && held.msgid.is_none()
                && held.encryption == Some(MessageEncryption::Unreadable)
                && held.sender == copy.sender
                && held.key.time_ms / 1_000 == copy.key.time_ms / 1_000
        };
        self.iter().find(is_it)
    }

    /// Let the row of one pushed line stand for the next line of the same message too. Returns the
    /// key of the row the next one had, with the one that stands for both.
    #[cfg(feature = "e2ee")]
    fn join_parts(&mut self, part: &str, next: &str) -> Option<(MessageKey, &ChatMessage)> {
        let key = self.get(part).filter(|held| held.pushed)?.key;
        let gone = self.get(next).map(|held| (held.pushed, held.key));
        if part == next || gone.is_some_and(|(is_pushed, _)| !is_pushed) {
            return None;
        }
        let gone = gone.map(|(_, gone)| gone);
        gone.inspect(|gone| drop(self.messages.remove(gone)));
        self.by_msgid.remove(part);
        self.by_msgid.insert(next.to_string(), key);
        let row = self.messages.get_mut(&key)?;
        row.msgid = Some(next.to_string());
        Some((gone?, row))
    }

    /// Our copy of a message, found by its id, or by what it says when it has none.
    pub(crate) fn held(&self, candidate: &ChatMessage) -> Option<&ChatMessage> {
        if let Some(msgid) = &candidate.msgid {
            return self.get(msgid);
        }
        let same_instant = MessageKey {
            time_ms: candidate.key.time_ms,
            seq: 0,
        }..MessageKey {
            time_ms: candidate.key.time_ms.saturating_add(1),
            seq: 0,
        };
        let mut twins = self.messages.range(same_instant).map(|(_, held)| held);
        twins.find(|held| {
            held.sender == candidate.sender
                && held.text == candidate.text
                && held.kind.is_same_event(&candidate.kind)
        })
    }

    /// True when a message with this id is already held.
    pub fn contains(&self, msgid: &str) -> bool {
        self.by_msgid.contains_key(msgid)
    }

    /// Look one up by its network id.
    pub fn get(&self, msgid: &str) -> Option<&ChatMessage> {
        self.messages.get(self.by_msgid.get(msgid)?)
    }

    /// Borrow one mutably by its network id, to attach a reaction or mark it redacted.
    pub(crate) fn get_mut(&mut self, msgid: &str) -> Option<&mut ChatMessage> {
        let key = *self.by_msgid.get(msgid)?;
        self.messages.get_mut(&key)
    }

    /// The newest messages older than `before`, oldest first, or the newest of all without one.
    pub fn page(&self, before: Option<MessageKey>, limit: usize) -> Vec<&ChatMessage> {
        let end = before.map_or(Bound::Unbounded, Bound::Excluded);
        let mut page: Vec<&ChatMessage> = self
            .messages
            .range((Bound::Unbounded, end))
            .rev()
            .take(limit)
            .map(|(_, message)| message)
            .collect();
        page.reverse();
        page
    }

    /// Every message, oldest first.
    pub fn iter(&self) -> btree_map::Values<'_, MessageKey, ChatMessage> {
        self.messages.values()
    }

    /// The most recent message.
    pub fn last(&self) -> Option<&ChatMessage> {
        self.messages.last_key_value().map(|(_, message)| message)
    }

    /// The oldest message held, which is where a history request should resume from.
    pub fn first(&self) -> Option<&ChatMessage> {
        self.messages.first_key_value().map(|(_, message)| message)
    }

    /// How many are held.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// True when nothing is held.
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
}

/// The first message of ours that says the same and has no id, unless something came before it that
/// was said long after the replayed one.
fn filed_by_us<'a>(
    log: impl Iterator<Item = &'a ChatMessage>,
    replayed: &ChatMessage,
) -> Option<MessageKey> {
    let plain = |message: &ChatMessage| obby_proto::strip_formatting(&message.text);
    let text = plain(replayed);
    let latest_ms = replayed.key.time_ms.saturating_add(LONGEST_SEND_MS);
    let mut first_late = u64::MAX;
    let mut ours = Vec::new();
    for held in log {
        if !held.own {
            if held.key.time_ms > latest_ms {
                first_late = first_late.min(held.key.seq);
            }
        } else if held.msgid.is_none() && held.kind == replayed.kind && plain(held) == text {
            ours.push(held.key);
        }
    }
    ours.into_iter().find(|key| key.seq < first_late)
}

/// When we came to a chat with these messages. We were there for the first one that came from neither
/// history nor a push, and else we come behind the last one.
fn came_at<'a>(messages: impl Iterator<Item = &'a ChatMessage> + Clone) -> u64 {
    let messages = messages.filter(|message| !message.pushed);
    let live = messages.clone().filter(|message| !message.historical);
    let first_live_ms = live.map(|message| message.key.time_ms).min();
    let newest_ms = messages.map(|message| message.key.time_ms).max();
    let before_live_ms = first_live_ms.map(|at_ms| at_ms.saturating_sub(1));
    before_live_ms.or(newest_ms).unwrap_or(0)
}

impl<'a> IntoIterator for &'a MessageLog {
    type Item = &'a ChatMessage;
    type IntoIter = btree_map::Values<'a, MessageKey, ChatMessage>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// What one member holds in one channel.
///
/// Only the channel-specific part. Who they are, what account they hold and whether they are away
/// are the same everywhere, so they live once on [`Person`] rather than being copied into every
/// channel they are in and drifting apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Membership {
    /// The prefix characters they hold here, highest rank first.
    pub prefixes: String,
}

impl Membership {
    /// Add a prefix, keeping the list in the server's rank order.
    pub(crate) fn grant(&mut self, prefix: char, order: &Prefix) {
        if self.prefixes.contains(prefix) {
            return;
        }
        self.prefixes.push(prefix);
        let mut ranked: Vec<char> = self.prefixes.chars().collect();
        ranked.sort_by_key(|c| order.rank(*c).unwrap_or(usize::MAX));
        self.prefixes = ranked.into_iter().collect();
    }

    /// Remove a prefix.
    pub(crate) fn revoke(&mut self, prefix: char) {
        self.prefixes.retain(|c| c != prefix);
    }
}

/// Someone we know about, held once however many channels we share.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Person {
    /// Their nick, as they spell it.
    pub nick: String,
    /// The account they are logged in as. This, their username, host, realname and whether they are an
    /// operator go when we no longer share a channel, so somebody else with the nick never has them.
    /// All but the nick goes when they leave.
    pub account: Option<String>,
    /// Their away message, when they are away.
    pub away: Option<String>,
    /// True when the server marks them as a bot.
    pub bot: bool,
    /// Their username, from their join, `NAMES`, `WHO` or `CHGHOST`.
    pub username: Option<String>,
    /// Their host, from the same.
    pub host: Option<String>,
    /// Their realname, from WHO.
    pub realname: Option<String>,
    /// True when the server marks them as an operator.
    pub operator: bool,
    /// Metadata the server holds, such as `display-name`, `color` and `avatar`.
    ///
    /// These are plain `draft/metadata-2` keys with no vendor prefix, despite everything else Obby
    /// adds being namespaced.
    pub metadata: BTreeMap<String, String>,
}

impl Person {
    /// Forget everything about who has this nick. Returns whether we knew any of it.
    fn forget(&mut self) -> bool {
        let nick = core::mem::take(&mut self.nick);
        let known = core::mem::take(self) != Self::default();
        self.nick = nick;
        known
    }

    /// Forget what makes this nick theirs, and keep how the reader knows them.
    fn forget_identity(&mut self) {
        self.username = None;
        self.host = None;
        self.realname = None;
        self.account = None;
        self.operator = false;
    }
}

impl Whois {
    /// True while no line of the reply said anything.
    pub(crate) fn is_empty(&self) -> bool {
        *self
            == Self {
                nick: self.nick.clone(),
                complete: self.complete,
                ..Self::default()
            }
    }
}

/// One person in one channel: who they are, and what they hold there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Member {
    /// Who they are.
    pub person: Person,
    /// The prefix characters they hold here, highest rank first.
    pub prefixes: String,
}

/// What a `WHOIS` said about someone.
///
/// A reply is nine numerics that arrive one at a time, so they are collected here and reported once,
/// when the closing `318` lands. A host that reacted to each numeric would redraw a profile card
/// nine times and show eight incomplete ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Whois {
    /// Their nick, as the server spells it.
    pub nick: String,
    /// Their username, from `311`.
    pub username: Option<String>,
    /// Their host, from `311`.
    pub host: Option<String>,
    /// Their realname, from `311`.
    pub realname: Option<String>,
    /// The server they are on, from `312`.
    pub server: Option<String>,
    /// What that server calls itself, from `312`.
    pub server_info: Option<String>,
    /// How the server describes their operator privileges, from `313`, when they have any.
    pub operator: Option<String>,
    /// The channels they are in, keeping the prefix each one carries, from `319`.
    pub channels: Vec<String>,
    /// The account they are logged in as, from `330`.
    pub account: Option<String>,
    /// Their away message, from `301`, when they are away.
    pub away: Option<String>,
    /// Their user modes, from `379`.
    pub modes: Option<String>,
    /// The security groups they are in, one `320` each in a batch.
    pub security_groups: Vec<String>,
    /// What else the server says, line by line, from `307`, `320` and `335`.
    pub notes: Vec<String>,
    /// Each connection we may see. A server that does not tell them apart gives one.
    pub sessions: Vec<WhoisSession>,
    /// How many connections they have, when the server says. It can be more than we may see.
    pub session_count: Option<u32>,
    /// True once the closing `318` arrived and there is nothing more to come.
    pub complete: bool,
}

/// Whether the connection of somebody else is encrypted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum LinkEncryption {
    /// It is.
    Encrypted {
        /// What the server says about it, such as `is using a Secure Connection [TLSv1.3]`.
        text: String,
    },
    /// It is not.
    Plain,
    /// The server does not say, and may keep it from us.
    #[default]
    Unknown,
}

/// One connection of someone a `WHOIS` is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct WhoisSession {
    /// The host it really comes from, often with a username, from `338` or `378`.
    pub host: Option<String>,
    /// Its address, from `338` or `378`.
    pub ip: Option<String>,
    /// Whether it is encrypted, from `671`.
    pub encryption: LinkEncryption,
    /// The fingerprint of its certificate, from `276`.
    pub certificate: Option<String>,
    /// How long it has been idle, from `317`.
    pub idle_s: Option<u32>,
    /// When it connected, in milliseconds since the Unix epoch, from `317`.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub signon_ms: Option<u64>,
    /// The two letters of its country, from `344`.
    pub country_code: Option<String>,
    /// The name of its country, from `344`.
    pub country: Option<String>,
    /// The network it comes from, such as `AS15169 [Google LLC]`, from `569`.
    pub network: Option<String>,
}

/// A channel we are in.
#[derive(Debug, Clone, Default)]
pub struct Channel {
    /// The name as the server spells it.
    pub name: String,
    /// The topic, when one is set.
    pub topic: Option<String>,
    /// Who set the topic.
    pub topic_by: Option<String>,
    /// When, in milliseconds since the Unix epoch.
    pub topic_at_ms: Option<u64>,
    /// Channel modes currently set, with their arguments.
    pub modes: BTreeMap<char, Option<String>>,
    /// Who is in it.
    pub members: BTreeMap<CaseFolded, Membership>,
    /// What was said.
    pub log: MessageLog,
    /// Messages from others after the read marker.
    pub unread: u32,
    /// Unread messages that mention us.
    pub mentions: u32,
    /// Metadata the server holds, such as `display-name`, `color`, `avatar` and `bot`.
    ///
    /// These are plain `draft/metadata-2` keys with no vendor prefix, despite everything else Obby
    /// adds being namespaced.
    pub metadata: BTreeMap<String, String>,
    /// How far we have read.
    pub read_marker: ReadMarker,
    /// Who is composing a message here right now.
    pub typing: BTreeSet<CaseFolded>,
    /// Modes by their name rather than their letter, from `draft/named-modes`.
    ///
    /// A letter means nothing without the server telling you what it does, and two servers spell
    /// the same feature differently. The names are stable, so this is what a user interface should
    /// show and what a setting should be keyed by.
    pub named_modes: BTreeMap<String, Option<String>>,
    /// True once the server listed the modes, so one we do not hold is not set.
    pub(crate) has_all_modes: bool,
}

impl Channel {
    /// What someone is here, from now on if they were not. `None` when the channel is full.
    pub(crate) fn member_or_insert(&mut self, key: CaseFolded) -> Option<&mut Membership> {
        if self.members.len() >= MAX_MEMBERS && !self.members.contains_key(&key) {
            return None;
        }
        Some(self.members.entry(key).or_default())
    }
}

/// A private conversation with one other person.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    /// Their nick, as they spell it.
    pub nick: String,
    /// What was said.
    pub log: MessageLog,
    /// Messages from them after the read marker.
    pub unread: u32,
    /// Unread messages that mention us.
    pub mentions: u32,
    /// How far we have read.
    pub read_marker: ReadMarker,
    /// Who is composing a message here right now.
    pub typing: BTreeSet<CaseFolded>,
}

/// Who we are on this connection.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct LocalUser {
    /// Our current nick.
    pub nick: String,
    /// The account we authenticated as.
    pub account: Option<String>,
    /// Our user modes.
    pub modes: String,
    /// Metadata the server holds, such as `display-name`, `color`, `avatar` and `bot`.
    ///
    /// These are plain `draft/metadata-2` keys with no vendor prefix, despite everything else Obby
    /// adds being namespaced.
    pub metadata: BTreeMap<String, String>,
    /// Our away message, when we are away.
    pub away: Option<String>,
}

/// A conversation the host let go of.
#[derive(Debug, Clone)]
struct Forgotten {
    nick: String,
    /// What was said up to this moment stays out of a new conversation.
    until_ms: u64,
}

/// Everything the connection knows.
#[derive(Debug, Clone)]
pub struct Model {
    /// Who we are.
    pub me: LocalUser,
    pub(crate) attention: Attention,
    channels: BTreeMap<CaseFolded, Channel>,
    conversations: BTreeMap<CaseFolded, Conversation>,
    forgotten: BTreeMap<CaseFolded, Forgotten>,
    /// When we last heard from any of those.
    forgotten_heard_ms: u64,
    people: BTreeMap<CaseFolded, Person>,
    /// How many more people may come before we look for the ones to forget.
    room_for_people: usize,
    whois: BTreeMap<CaseFolded, Whois>,
    retention: usize,
    next_seq: u64,
}

impl Default for Model {
    fn default() -> Self {
        Self::with_retention(DEFAULT_RETENTION)
    }
}

impl Model {
    /// An empty model with this retention limit per target.
    pub fn with_retention(retention: usize) -> Self {
        Self {
            me: LocalUser::default(),
            attention: Attention::default(),
            channels: BTreeMap::new(),
            conversations: BTreeMap::new(),
            forgotten: BTreeMap::new(),
            forgotten_heard_ms: 0,
            people: BTreeMap::new(),
            room_for_people: MAX_STRANGERS,
            whois: BTreeMap::new(),
            retention: retention.max(1),
            next_seq: 0,
        }
    }

    /// Mark every message we hold again, and give the chats whose counts that changes.
    pub(crate) fn mark_ignored(&mut self, casemapping: Casemapping) -> Vec<(String, Chat<'_>)> {
        let channels = self.channels.values_mut();
        let channels = channels.map(|channel| (channel.name.clone(), Chat::from(channel)));
        let conversations = self.conversations.values_mut();
        let conversations = conversations.map(|query| (query.nick.clone(), Chat::from(query)));
        let ignored = self.attention.ignored(casemapping);
        let mut changed = Vec::new();
        for (name, mut chat) in channels.chain(conversations) {
            for message in chat.log.messages.values_mut() {
                ignored.mark(message);
            }
            if chat.recount() {
                changed.push((name, chat));
            }
        }
        changed
    }

    /// Who is typing and ignored, with the chat they type in.
    pub(crate) fn ignored_typing(&self, casemapping: Casemapping) -> Vec<(CaseFolded, CaseFolded)> {
        let ignored = self.attention.ignored(casemapping);
        let is_ignored = |who: &&CaseFolded| {
            let person = self.people.get(*who);
            let username = person.and_then(|person| person.username.as_deref());
            let host = person.and_then(|person| person.host.as_deref());
            ignored.matches(who.as_str(), username, host)
        };
        let channels = self.channels.iter().map(|(key, chat)| (key, &chat.typing));
        let people = self
            .conversations
            .iter()
            .map(|(key, chat)| (key, &chat.typing));
        let typing = channels.chain(people).flat_map(|(chat, typing)| {
            let ignored = typing.iter().filter(is_ignored);
            ignored.map(move |who| (chat.clone(), who.clone()))
        });
        typing.collect()
    }

    /// Change how many messages every target keeps, dropping the oldest where one holds more.
    pub(crate) fn set_retention(&mut self, retention: usize) {
        self.retention = retention.max(1);
        let channels = self.channels.values_mut().map(unread::Chat::from);
        let conversations = self.conversations.values_mut().map(unread::Chat::from);
        for mut chat in channels.chain(conversations) {
            chat.log.retention = self.retention;
            chat.log.trim();
            chat.recount();
        }
    }

    /// The next sequence number, which breaks timestamp ties in arrival order.
    pub(crate) fn next_message_key(&mut self, time_ms: u64) -> MessageKey {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        MessageKey { time_ms, seq }
    }

    /// Keep new messages from getting the key of one a host stored.
    pub(crate) fn reserve_message_key(&mut self, key: MessageKey) {
        self.next_seq = self.next_seq.max(key.seq.wrapping_add(1));
    }

    /// When we last heard from any chat, or 0.
    pub(crate) fn heard_ms(&self) -> u64 {
        let channels = self.channels.values().map(|channel| &channel.log);
        let people = self.conversations.values().map(|query| &query.log);
        let heard = channels.chain(people).map(|log| log.heard_ms);
        heard.chain([self.forgotten_heard_ms]).max().unwrap_or(0)
    }

    /// File every chat again under the casemapping the server just stated. Returns both names of each
    /// two chats that are one from now on, first the one that is gone.
    pub(crate) fn refold(&mut self, casemapping: Casemapping) -> Vec<(String, String)> {
        let mut merged = Vec::new();
        for gone in core::mem::take(&mut self.forgotten).into_values() {
            self.forget_until(casemapping.fold(&gone.nick), &gone.nick, gone.until_ms);
        }
        for channel in core::mem::take(&mut self.channels).into_values() {
            let key = casemapping.fold(&channel.name);
            let held = self.channels.get(&key).map(|held| held.name.clone());
            merged.extend(held.map(|held| (held, channel.name.clone())));
            unread::file(&mut self.channels, key, channel);
        }
        for query in core::mem::take(&mut self.conversations).into_values() {
            let key = casemapping.fold(&query.nick);
            let held = self.conversations.get(&key).map(|held| held.nick.clone());
            merged.extend(held.map(|held| (held, query.nick.clone())));
            unread::file(&mut self.conversations, key, query);
        }
        merged
    }

    /// A channel by name, folded with the server's casemapping.
    pub fn channel(&self, key: &CaseFolded) -> Option<&Channel> {
        self.channels.get(key)
    }

    /// A channel, created if we have not seen it.
    pub(crate) fn channel_or_insert(&mut self, key: CaseFolded, name: &str) -> &mut Channel {
        let retention = self.retention;
        self.channels.entry(key).or_insert_with(|| Channel {
            name: name.to_string(),
            log: MessageLog::with_retention(retention),
            ..Channel::default()
        })
    }

    /// Every channel, for changing what is in them.
    pub(crate) fn channels_mut(&mut self) -> btree_map::IterMut<'_, CaseFolded, Channel> {
        self.channels.iter_mut()
    }

    /// A channel we already know, for changing what is in it.
    pub(crate) fn channel_mut(&mut self, key: &CaseFolded) -> Option<&mut Channel> {
        self.channels.get_mut(key)
    }

    /// Forget a channel, which is what leaving one means.
    pub(crate) fn remove_channel(&mut self, key: &CaseFolded) -> Option<Channel> {
        self.channels.remove(key)
    }

    /// Every channel, in folded name order.
    pub fn channels(&self) -> btree_map::Iter<'_, CaseFolded, Channel> {
        self.channels.iter()
    }

    /// A private conversation.
    pub fn conversation(&self, key: &CaseFolded) -> Option<&Conversation> {
        self.conversations.get(key)
    }

    /// A private conversation, created if we have not seen it. When we hold too many, the one we
    /// heard from the longest ago makes room.
    pub(crate) fn conversation_or_insert(
        &mut self,
        key: CaseFolded,
        nick: &str,
    ) -> &mut Conversation {
        if self.conversations.len() >= MAX_CONVERSATIONS && !self.conversations.contains_key(&key) {
            let heard = |chat: &(&CaseFolded, &Conversation)| chat.1.log.heard_ms;
            let stale = self.conversations.iter().min_by_key(heard);
            if let Some(stale) = stale.map(|(key, _)| key.clone()) {
                self.conversations.remove(&stale);
            }
        }
        let retention = self.retention;
        self.conversations
            .entry(key)
            .or_insert_with(|| Conversation {
                nick: nick.to_string(),
                log: MessageLog::with_retention(retention),
                ..Conversation::default()
            })
    }

    /// Forget one private conversation, and return it.
    pub(crate) fn forget_conversation(&mut self, key: &CaseFolded) -> Option<Conversation> {
        let query = self.conversations.remove(key)?;
        self.forget_stranger(key);
        let newest_ms = query.log.last().map_or(0, |message| message.key.time_ms);
        self.forget_until(key.clone(), &query.nick, newest_ms);
        self.forgotten_heard_ms = self.forgotten_heard_ms.max(query.log.heard_ms);
        Some(query)
    }

    /// Keep what was said up to this moment out of a conversation the host let go of.
    pub(crate) fn forget_until(&mut self, key: CaseFolded, nick: &str, until_ms: u64) {
        let gone = self.forgotten.entry(key).or_insert_with(|| Forgotten {
            nick: nick.to_string(),
            until_ms,
        });
        gone.until_ms = gone.until_ms.max(until_ms);
        if self.forgotten.len() > MAX_CONVERSATIONS {
            let oldest = self.forgotten.iter().min_by_key(|(_, gone)| gone.until_ms);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                self.forgotten.remove(&oldest);
            }
        }
    }

    /// The moment up to which the host let go of a conversation.
    pub(crate) fn forgotten_ms(&self, key: &CaseFolded) -> Option<u64> {
        self.forgotten.get(key).map(|gone| gone.until_ms)
    }

    /// The host wants to see an old conversation again.
    pub(crate) fn unforget(&mut self, key: &CaseFolded) {
        self.forgotten.remove(key);
    }

    /// Forget every private conversation.
    pub(crate) fn forget_conversations(&mut self) {
        self.conversations.clear();
        self.forgotten.clear();
        self.forgotten_heard_ms = 0;
        self.forget_strangers();
    }

    /// Record that someone started or stopped composing a message somewhere.
    ///
    /// Returns true when this changed anything, so a caller does not report a state that already
    /// held. A typing indicator repeats on a timer, and re-reporting each repeat makes it flicker.
    pub(crate) fn set_typing(
        &mut self,
        target: &CaseFolded,
        who: CaseFolded,
        typing: bool,
    ) -> bool {
        let set = match self.channels.get_mut(target) {
            Some(channel) => &mut channel.typing,
            None => match self.conversations.get_mut(target) {
                Some(query) => &mut query.typing,
                None => return false,
            },
        };
        if typing {
            set.len() < MAX_TYPING && set.insert(who)
        } else {
            set.remove(&who)
        }
    }

    /// Everyone composing a message in this chat, who no longer is from now on, and its name.
    pub(crate) fn take_typing(
        &mut self,
        chat: &CaseFolded,
    ) -> Option<(String, BTreeSet<CaseFolded>)> {
        if let Some(channel) = self.channels.get_mut(chat) {
            return Some((channel.name.clone(), core::mem::take(&mut channel.typing)));
        }
        let query = self.conversations.get_mut(chat)?;
        Some((query.nick.clone(), core::mem::take(&mut query.typing)))
    }

    /// What was said in a channel or a private conversation.
    pub fn log(&self, key: &CaseFolded) -> Option<&MessageLog> {
        match self.channels.get(key) {
            Some(channel) => Some(&channel.log),
            None => self.conversations.get(key).map(|query| &query.log),
        }
    }

    pub(crate) fn log_mut(&mut self, key: &CaseFolded) -> Option<&mut MessageLog> {
        match self.channels.get_mut(key) {
            Some(channel) => Some(&mut channel.log),
            None => self.conversations.get_mut(key).map(|query| &mut query.log),
        }
    }

    /// One member of a channel we are in.
    pub fn member(&self, channel: &CaseFolded, who: &CaseFolded) -> Option<Member> {
        let membership = self.channels.get(channel)?.members.get(who)?;
        Some(self.member_of(who, membership))
    }

    /// Everyone in a channel we are in, in folded nick order.
    pub fn members(&self, channel: &CaseFolded) -> impl Iterator<Item = Member> + '_ {
        self.channels
            .get(channel)
            .into_iter()
            .flat_map(|channel| &channel.members)
            .map(|(who, membership)| self.member_of(who, membership))
    }

    fn member_of(&self, who: &CaseFolded, membership: &Membership) -> Member {
        Member {
            person: self.people.get(who).cloned().unwrap_or_else(|| Person {
                nick: who.as_str().to_string(),
                ..Person::default()
            }),
            prefixes: membership.prefixes.clone(),
        }
    }

    /// Someone we know about.
    pub fn person(&self, key: &CaseFolded) -> Option<&Person> {
        self.people.get(key)
    }

    /// Someone we know about, remembered from now on if we did not already.
    pub(crate) fn person_or_insert(&mut self, key: CaseFolded, nick: &str) -> &mut Person {
        if !self.people.contains_key(&key) {
            self.make_room_for_a_person();
        }
        self.people.entry(key).or_insert_with(|| Person {
            nick: nick.to_string(),
            ..Person::default()
        })
    }

    /// Forgetting strangers looks at everyone, so we do it once as many people came as we knew.
    fn make_room_for_a_person(&mut self) {
        if self.room_for_people == 0 {
            self.forget_strangers();
            self.room_for_people = self.people.len().max(MAX_STRANGERS);
        }
        self.room_for_people -= 1;
        if self.people.len() >= MAX_PEOPLE {
            self.people.pop_first();
        }
    }

    /// What the last `WHOIS` said about someone.
    pub fn whois(&self, key: &CaseFolded) -> Option<&Whois> {
        self.whois.get(key)
    }

    /// Forget the record of a nick nobody has. Returns whether a `WHOIS` still waited to fill it in.
    pub(crate) fn forget_whois_of(&mut self, who: &CaseFolded) -> bool {
        self.whois
            .remove(who)
            .is_some_and(|record| !record.complete)
    }

    fn forget_answered_whois(&mut self, who: &CaseFolded) -> Option<Whois> {
        let is_answered = self.whois.get(who).is_some_and(|record| record.complete);
        is_answered.then(|| self.whois.remove(who)).flatten()
    }

    /// The record a `WHOIS` reply is filling in.
    ///
    /// A record whose `318` already arrived is replaced rather than added to, because the numerics a
    /// second reply leaves out are the ones that stopped being true: an operator who deopered sends
    /// no `313` to say so.
    pub(crate) fn whois_or_insert(&mut self, key: CaseFolded, nick: &str) -> &mut Whois {
        // a server decides how many nicks it names in these numerics, so without a ceiling it
        // decides how much memory we hold; the oldest complete record goes first
        if self.whois.len() >= MAX_WHOIS_RECORDS && !self.whois.contains_key(&key) {
            let stale = self
                .whois
                .iter()
                .find(|(_, record)| record.complete)
                .or_else(|| self.whois.iter().next())
                .map(|(key, _)| key.clone());
            if let Some(stale) = stale {
                self.whois.remove(&stale);
            }
        }
        let record = self.whois.entry(key).or_default();
        if record.complete || record.nick.is_empty() {
            *record = Whois {
                nick: nick.to_string(),
                ..Whois::default()
            };
        }
        record
    }

    /// Every `WHOIS` record held, in folded nick order.
    pub fn whois_records(&self) -> btree_map::Iter<'_, CaseFolded, Whois> {
        self.whois.iter()
    }

    /// A `WHOIS` record we already hold, for filling in as its numerics arrive.
    pub(crate) fn whois_mut(&mut self, key: &CaseFolded) -> Option<&mut Whois> {
        self.whois.get_mut(key)
    }

    /// Every private conversation.
    pub fn conversations(&self) -> btree_map::Iter<'_, CaseFolded, Conversation> {
        self.conversations.iter()
    }

    pub(crate) fn conversations_mut(&mut self) -> btree_map::IterMut<'_, CaseFolded, Conversation> {
        self.conversations.iter_mut()
    }

    /// Rename someone everywhere they appear, which is what a NICK means.
    ///
    /// Membership is keyed by the folded nick, so a rename has to move every entry rather than edit
    /// one field, and a fold that only lowercases ASCII would leave duplicates behind on any server
    /// that folds the bracket alphabet.
    pub(crate) fn rename(&mut self, casemapping: Casemapping, from: &str, to: &str) {
        let (old, new) = (casemapping.fold(from), casemapping.fold(to));
        for channel in self.channels.values_mut() {
            if let Some(membership) = channel.members.remove(&old) {
                channel.members.insert(new.clone(), membership);
            }
        }
        if let Some(mut query) = self.conversations.remove(&old) {
            query.nick = to.to_string();
            unread::file(&mut self.conversations, new.clone(), query);
        }
        if let Some(gone) = self.forgotten.remove(&old) {
            self.forget_until(new.clone(), to, gone.until_ms);
        }
        if let Some(mut person) = self.people.remove(&old) {
            person.nick = to.to_string();
            self.people.insert(new.clone(), person);
        }
        // one that still waits is about the nick, whoever has it
        let whois = self.forget_answered_whois(&old);
        self.forget_answered_whois(&new);
        if let Some(mut whois) = whois {
            whois.nick = to.to_string();
            self.whois.entry(new).or_insert(whois);
        }
        if casemapping.eq(&self.me.nick, from) {
            self.me.nick = to.to_string();
        }
    }

    /// Move a channel to a new name, keeping everything in it. Returns whether we were in it.
    ///
    /// The map is keyed by the folded name, so a rename has to move the entry: editing the name in
    /// place leaves every later lookup of the new name missing a channel we are still sitting in.
    pub(crate) fn rename_channel(
        &mut self,
        casemapping: Casemapping,
        from: &str,
        to: &str,
    ) -> bool {
        let Some(mut channel) = self.channels.remove(&casemapping.fold(from)) else {
            return false;
        };
        channel.name = to.to_string();
        unread::file(&mut self.channels, casemapping.fold(to), channel);
        true
    }

    /// True while the server tells us when somebody with this nick leaves or takes another.
    pub(crate) fn shares_channel(&self, who: &CaseFolded) -> bool {
        let is_member = |channel: &Channel| channel.members.contains_key(who);
        self.channels.values().any(is_member)
    }

    /// Forget someone who left, unless we share a channel, so nobody else with the nick looks like
    /// them. Of somebody we have a conversation with the nick stays. Returns whether we still know
    /// them and anything else went.
    pub(crate) fn forget_stranger(&mut self, who: &CaseFolded) -> bool {
        let is_me = |person: &Person| person.nick == self.me.nick;
        if self.people.get(who).is_some_and(is_me) || self.shares_channel(who) {
            return false;
        }
        self.forget_answered_whois(who);
        if self.conversations.contains_key(who) {
            return self.people.get_mut(who).is_some_and(Person::forget);
        }
        self.people.remove(who);
        false
    }

    /// Forget who has each nick we share no channel with, because the server no longer tells us when
    /// somebody else takes it.
    pub(crate) fn forget_identities(&mut self) {
        let members = members_of(&self.channels);
        for (who, person) in &mut self.people {
            if person.nick != self.me.nick && !members.contains(who) {
                person.forget_identity();
            }
        }
    }

    /// Forget everyone we share neither a channel nor a conversation with.
    fn forget_strangers(&mut self) {
        let mut keep = members_of(&self.channels);
        keep.extend(self.conversations.keys());
        self.people
            .retain(|key, person| keep.contains(key) || person.nick == self.me.nick);
    }

    /// Forget every WHOIS record.
    ///
    /// A record describes someone as the server saw them on one connection. A reply cut short by a
    /// dead link would otherwise leave fields behind for the next connection to merge into.
    pub(crate) fn forget_whois(&mut self) {
        self.whois.clear();
    }

    /// Remove someone from every channel, which is what a QUIT means. Returns where they were.
    pub(crate) fn remove_everywhere(&mut self, who: &CaseFolded) -> Vec<CaseFolded> {
        let mut left = Vec::new();
        for (key, channel) in &mut self.channels {
            if channel.members.remove(who).is_some() {
                left.push(key.clone());
            }
        }
        left
    }
}

/// Everyone in any of these channels.
fn members_of(channels: &BTreeMap<CaseFolded, Channel>) -> BTreeSet<&CaseFolded> {
    channels
        .values()
        .flat_map(|channel| channel.members.keys())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(seq: u64, time_ms: u64, sender: &str, text: &str) -> ChatMessage {
        let mut message =
            ChatMessage::new(MessageKey { time_ms, seq }, sender, MessageKind::Privmsg);
        message.text = text.to_string();
        message
    }

    fn with_id(mut message: ChatMessage, msgid: &str) -> ChatMessage {
        message.msgid = Some(msgid.to_string());
        message
    }

    #[test]
    fn orders_by_timestamp_not_by_arrival() {
        let mut log = MessageLog::default();
        assert!(log.insert(message(0, 200, "a", "second")));
        assert!(log.insert(message(1, 100, "a", "first")));
        let texts: Vec<&str> = log.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            ["first", "second"],
            "a backfilled message sorts into place"
        );
    }

    #[test]
    fn breaks_a_timestamp_tie_by_arrival() {
        let mut log = MessageLog::default();
        log.insert(message(0, 100, "a", "one"));
        log.insert(message(1, 100, "a", "two"));
        log.insert(message(2, 100, "a", "three"));
        let texts: Vec<&str> = log.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["one", "two", "three"]);
    }

    #[test]
    fn refuses_a_message_it_already_has_by_id() {
        let mut log = MessageLog::default();
        assert!(log.insert(with_id(message(0, 100, "a", "hi"), "x1")));
        assert!(
            !log.insert(with_id(message(1, 100, "a", "hi"), "x1")),
            "a bouncer replaying the same msgid must not double up"
        );
        assert_eq!(log.len(), 1);
    }

    #[test]
    fn refuses_an_identical_message_with_no_id() {
        let mut log = MessageLog::default();
        let replayed = |seq| ChatMessage {
            historical: true,
            ..message(seq, 100, "a", "hi")
        };
        assert!(log.insert(replayed(0)));
        assert!(!log.insert(replayed(1)));
        assert_eq!(log.len(), 1);
    }

    #[test]
    fn the_same_words_said_twice_in_a_moment_are_two_messages() {
        let mut log = MessageLog::default();
        assert!(log.insert(message(0, 100, "a", "hi")));
        assert!(log.insert(message(1, 100, "a", "hi")));
    }

    #[test]
    fn a_message_holds_a_bounded_number_of_reactions() {
        let mut held = message(0, 100, "a", "hi");
        let react = |by: usize, emoji: usize| MessageEdit::React {
            by: alloc::format!("n{by}"),
            emoji: alloc::format!("e{emoji}"),
            username: None,
            host: None,
        };
        for n in 0..1000 {
            held.apply(&react(0, n), Casemapping::Ascii);
            held.apply(&react(n, 0), Casemapping::Ascii);
        }
        assert_eq!(held.reactions.len(), MAX_EMOJI);
        assert_eq!(held.reactions["e0"].len(), MAX_REACTORS);
        assert!(!held.apply(&react(0, 5000), Casemapping::Ascii));
    }

    #[test]
    fn keeps_the_same_text_at_a_different_instant() {
        let mut log = MessageLog::default();
        assert!(log.insert(message(0, 100, "a", "hi")));
        assert!(
            log.insert(message(1, 101, "a", "hi")),
            "saying it twice is not a duplicate"
        );
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn keeps_the_same_text_from_a_different_sender() {
        let mut log = MessageLog::default();
        assert!(log.insert(message(0, 100, "a", "hi")));
        assert!(log.insert(message(1, 100, "b", "hi")));
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn trims_the_oldest_once_it_is_full() {
        let mut log = MessageLog::with_retention(3);
        for i in 0..5 {
            log.insert(message(i, 100 + i, "a", "x"));
        }
        assert_eq!(log.len(), 3);
        assert_eq!(log.first().map(|m| m.key.time_ms), Some(102));
        assert_eq!(log.last().map(|m| m.key.time_ms), Some(104));
    }

    #[test]
    fn trimming_forgets_the_id_index_too() {
        let mut log = MessageLog::with_retention(2);
        log.insert(with_id(message(0, 100, "a", "x"), "old"));
        log.insert(with_id(message(1, 101, "a", "x"), "mid"));
        log.insert(with_id(message(2, 102, "a", "x"), "new"));
        assert!(
            !log.contains("old"),
            "a dropped message must not linger in the index"
        );
        assert!(log.contains("new"));
        assert_eq!(log.get("old"), None);
    }

    #[test]
    fn the_cap_applies_to_backfill_the_same_way() {
        let mut log = MessageLog::with_retention(2);
        log.insert(message(0, 300, "a", "live"));
        log.insert(message(1, 100, "a", "old"));
        log.insert(message(2, 200, "a", "older"));
        assert_eq!(log.len(), 2);
        let texts: Vec<&str> = log.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            ["older", "live"],
            "the oldest goes, whichever way it arrived"
        );
    }

    #[test]
    fn finds_a_message_again_to_react_to_it() {
        let mut log = MessageLog::default();
        log.insert(with_id(message(0, 100, "a", "hi"), "x1"));
        let found = log.get_mut("x1").expect("the message is there");
        found
            .reactions
            .entry("👍".to_string())
            .or_default()
            .push("b".to_string());
        assert_eq!(log.get("x1").map(|m| m.reactions.len()), Some(1));
    }

    #[test]
    fn we_find_our_own_message_by_looking_at_each_held_one_once() {
        let ours = |seq| ChatMessage {
            own: true,
            ..message(seq, 200_000 + seq, "me", "hello")
        };
        let log: Vec<ChatMessage> = core::iter::once(message(0, 200_000, "bob", "late"))
            .chain((1..100).map(ours))
            .collect();
        let find = |time_ms| {
            let looks = core::cell::Cell::new(0);
            let looked = log.iter().inspect(|_| looks.set(looks.get() + 1));
            let found = filed_by_us(looked, &message(0, time_ms, "me", "hello"));
            (found.map(|key| key.seq), looks.get())
        };
        assert_eq!(find(1), (None, 100), "bob spoke first, and long after that");
        assert_eq!(find(200_000), (Some(1), 100));
    }

    #[test]
    fn ranks_prefixes_in_the_servers_order_not_the_order_granted() {
        let order = Prefix::parse("(qaohv)~&@%+").expect("valid prefix");
        let mut member = Membership::default();
        member.grant('+', &order);
        member.grant('~', &order);
        member.grant('@', &order);
        assert_eq!(member.prefixes, "~@+");
        member.revoke('~');
        assert_eq!(member.prefixes, "@+");
    }

    #[test]
    fn granting_the_same_prefix_twice_changes_nothing() {
        let order = Prefix::default();
        let mut member = Membership::default();
        member.grant('@', &order);
        member.grant('@', &order);
        assert_eq!(member.prefixes, "@");
    }

    #[test]
    fn a_rename_moves_the_member_rather_than_leaving_a_twin() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::default();
        model
            .channel_or_insert(map.fold("#obby"), "#obby")
            .members
            .insert(map.fold("[nick]"), Membership::default());
        model.person_or_insert(map.fold("[nick]"), "[nick]");

        model.rename(map, "[nick]", "{NICK}2");

        let channel = model.channel(&map.fold("#obby")).expect("channel");
        assert_eq!(
            channel.members.len(),
            1,
            "folding {{}} onto [] must not leave two entries"
        );
        assert!(channel.members.contains_key(&map.fold("{nick}2")));
        assert_eq!(
            model.person(&map.fold("{nick}2")).map(|p| p.nick.as_str()),
            Some("{NICK}2"),
            "the person is renamed once, not once per channel"
        );
    }

    #[test]
    fn a_rename_of_ourselves_updates_who_we_are() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::default();
        model.me.nick = "me".to_string();
        model.rename(map, "ME", "you");
        assert_eq!(
            model.me.nick, "you",
            "the server may echo our nick in any case"
        );
    }

    #[test]
    fn a_quit_reports_every_channel_they_were_in() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::default();
        for name in ["#a", "#b", "#c"] {
            model
                .channel_or_insert(map.fold(name), name)
                .members
                .insert(map.fold("bob"), Membership::default());
        }
        model
            .channel_or_insert(map.fold("#c"), "#c")
            .members
            .remove(&map.fold("bob"));

        let left = model.remove_everywhere(&map.fold("bob"));
        assert_eq!(left, [map.fold("#a"), map.fold("#b")]);
    }

    #[test]
    fn retention_reaches_every_target_it_creates() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::with_retention(2);
        let channel = model.channel_or_insert(map.fold("#a"), "#a");
        for i in 0..4 {
            channel.log.insert(message(i, 100 + i, "a", "x"));
        }
        assert_eq!(channel.log.len(), 2);

        let query = model.conversation_or_insert(map.fold("bob"), "bob");
        for i in 0..4 {
            query.log.insert(message(i, 100 + i, "bob", "x"));
        }
        assert_eq!(query.log.len(), 2);
    }

    #[test]
    fn a_new_retention_reaches_every_target_it_holds() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::with_retention(4);
        let channel = model.channel_or_insert(map.fold("#a"), "#a");
        for i in 0..4 {
            channel.log.insert(message(i, 100 + i, "a", "x"));
        }
        model.set_retention(2);
        let channel = model.channel_or_insert(map.fold("#a"), "#a");
        assert_eq!(channel.log.len(), 2);
        channel.log.insert(message(9, 200, "a", "x"));
        assert_eq!(channel.log.len(), 2);
    }

    #[test]
    fn someone_new_still_has_a_place_when_we_hold_too_many_people() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::default();
        for n in 0..=MAX_PEOPLE {
            let (nick, channel) = (alloc::format!("n{n:05}"), alloc::format!("#{}", n % 3));
            model.person_or_insert(map.fold(&nick), &nick);
            let channel = model.channel_or_insert(map.fold(&channel), &channel);
            channel.member_or_insert(map.fold(&nick));
        }
        assert_eq!(model.people.len(), MAX_PEOPLE);
        assert!(model.person(&map.fold("n00000")).is_none());
        assert!(model.person(&map.fold("n50000")).is_some());
    }

    #[test]
    fn a_default_model_keeps_more_than_one_message() {
        let map = Casemapping::Rfc1459;
        let mut model = Model::default();
        let channel = model.channel_or_insert(map.fold("#a"), "#a");
        for i in 0..10 {
            channel.log.insert(message(i, 100 + i, "a", "x"));
        }
        assert_eq!(channel.log.len(), 10);
    }

    #[test]
    fn sequence_numbers_never_repeat() {
        let mut model = Model::default();
        let first = model.next_message_key(100);
        let second = model.next_message_key(100);
        assert!(second > first);
    }
}

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use super::*;

    #[test]
    fn a_stored_row_keeps_its_netsplit_and_an_older_one_loads_without_it() {
        for netsplit in [true, false] {
            let quit = MessageKind::Quit { netsplit };
            let stored = serde_json::to_string(&quit).expect("a host stores it");
            let loaded: MessageKind = serde_json::from_str(&stored).expect("and loads it");
            assert_eq!(loaded, quit);
        }
        let older: Vec<MessageKind> =
            serde_json::from_str(r#"[{"type":"join"},{"type":"quit"}]"#).expect("both load");
        let (netjoin, netsplit) = (false, false);
        assert_eq!(
            older,
            [
                MessageKind::Join { netjoin },
                MessageKind::Quit { netsplit }
            ]
        );
    }
}
