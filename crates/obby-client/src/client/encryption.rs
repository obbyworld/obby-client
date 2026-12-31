//! Encrypted private chats on a connection: which lines are frames, and which must become frames.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::{MessageSource, MessageTag, RawMessage};

use super::compose::{Piece, packed};
use super::reads::names_in;
use super::sending::Proof;
use super::{Client, ConnectionPhase, Event};
use crate::command::SendOptions;
use crate::e2ee::{
    BODY_MARKER, Body, Carrier, Chats, EncryptedFile, EncryptionAction, EncryptionProblem, Env,
    FileError, MAX_TEXT_BYTES, Opened, Output, SavedKeys, SealedFile, TAG, WithheldReason,
    caption_needs_its_own_message, fragment_id, seal_file,
};
use crate::model::{MessageEncryption, MessageLog};
use crate::secret::Secret;
use crate::session;

/// The reply tags stay readable, because the server needs them to thread a conversation.
const TAGS_KEPT: [&str; 4] = ["+reply", "+draft/reply", "+draft/channel-context", "label"];

/// What says that the user is typing.
const TYPING_TAGS: [&str; 2] = ["+typing", "+draft/typing"];

/// How many of the raw lines we encrypted wait for the server to echo them.
const MAX_AWAITED: usize = 64;

/// What became of a line on its way to somebody.
pub(super) enum Gate {
    /// The gate has no say in it, so it goes as it is.
    Open,
    /// It said something that is not text, and only what the server may know went out. True when
    /// that was anything.
    Changed(bool),
    /// It went out encrypted.
    Sealed(Sealed),
    Withheld(Withheld),
}

/// A message that went out encrypted, to show once the server took it.
#[derive(Debug)]
pub(super) struct Sealed {
    nick: String,
    /// The last tag value we sent for it. The echo carries that value back.
    value: String,
    text: Secret,
    tags: Vec<MessageTag>,
    encryption: MessageEncryption,
}

/// A message that did not go out.
pub(super) struct Withheld {
    nick: String,
    text: Secret,
    pub(super) reason: WithheldReason,
}

impl Withheld {
    fn new(nick: &str, text: &str, reason: WithheldReason) -> Self {
        Self {
            nick: nick.to_string(),
            text: text.into(),
            reason,
        }
    }
}

/// What we know about a message with an id that only its reader may read.
#[derive(Debug, Default)]
pub(super) struct Private {
    /// What its first part carries.
    file: Option<EncryptedFile>,
    /// The last tag value we sent for each part.
    frames: Vec<(usize, String)>,
}

impl Private {
    pub(super) fn file_of(&self, part: usize) -> Option<&EncryptedFile> {
        self.file.as_ref().filter(|_| part == 0)
    }

    pub(super) fn encryption_of(&self, part: usize) -> MessageEncryption {
        match self.file_of(part) {
            Some(file) => MessageEncryption::File { file: file.clone() },
            None => MessageEncryption::Encrypted,
        }
    }

    pub(super) fn went_out(&mut self, part: usize, sealed: Sealed) {
        self.frames.push((part, sealed.value));
    }

    pub(super) fn part_sent_as(&self, value: &str) -> Option<usize> {
        let sent = self.frames.iter().find(|(_, frame)| frame == value);
        sent.map(|(part, _)| *part)
    }
}

/// Whether a tag goes beside an encrypted message, where the server reads it.
pub(super) fn stays_readable(tag: &MessageTag) -> bool {
    TAGS_KEPT.contains(&tag.key.as_str())
}

/// Cut a private message into parts that each fit in one line, with `around` bytes to spare in each.
/// A caption that has no room beside its file follows it.
pub(super) fn private_parts(
    lines: &[String],
    around: usize,
    options: &SendOptions,
) -> Vec<Vec<Piece>> {
    let caption = lines.join("\n");
    let mut parts = match &options.file {
        Some(file) if !caption_needs_its_own_message(file, &caption) => {
            return alloc::vec![alloc::vec![Piece::line(caption)]];
        }
        Some(_) => alloc::vec![Piece::line("")],
        None => Vec::new(),
    };
    parts.extend(packed(lines, MAX_TEXT_BYTES - around));
    parts.into_iter().map(|part| alloc::vec![part]).collect()
}

impl Client {
    /// Load what the last run stored.
    ///
    /// Call it once, before [`Client::handle_connected`]. The engine learns here which chats are
    /// encrypted, so until then it lets plain text out to all of them, and it can encrypt none. On
    /// a first run pass the default value. Keys
    /// we cannot use are reported with [`Event::KeysRejected`], and then nothing private is sent
    /// until the host loads others or sends [`Command::ResetEncryptionIdentity`](crate::Command).
    ///
    /// ```
    /// use obby_client::{Client, Command, Config, EncryptionAction, Event, Now, SavedKeys};
    ///
    /// let mut client = Client::new(Config::new("mynick"));
    /// client.seed_random([7; 32]); // from the platform's secure generator
    /// client.load_keys(SavedKeys::default());
    /// let encrypt = Command::Encryption {
    ///     nick: "bob".into(),
    ///     action: EncryptionAction::Start,
    /// };
    /// let now = Now {
    ///     monotonic_ms: 0,
    ///     unix_ms: 1_788_688_770_000,
    /// };
    /// client.send(encrypt, now);
    ///
    /// let changed = core::iter::from_fn(|| client.poll_event())
    ///     .find_map(|event| match event {
    ///         Event::KeysChanged { saved } => Some(saved), // store this
    ///         _ => None,
    ///     });
    /// assert!(changed.expect("the user's choice is worth keeping").peers[0].encrypted);
    /// ```
    pub fn load_keys(&mut self, saved: SavedKeys) {
        self.chats.load(saved);
        self.flush_encryption();
    }

    /// The number others compare to be sure they encrypt with us. There is none before the first
    /// encrypted chat.
    pub fn safety_number(&self) -> Option<String> {
        self.chats.safety_number()
    }

    /// Encrypt a file with a key of its own, ready to upload.
    pub fn encrypt_file(&mut self, file: &[u8]) -> Result<SealedFile, FileError> {
        let random = self.random.as_mut().ok_or(FileError::NoRandomness)?;
        seal_file(file, random)
    }

    pub(super) fn act_on_encryption(&mut self, nick: &str, action: EncryptionAction) {
        if let Some(nick) = self.person_in(nick) {
            self.with_chats(|chats, env| chats.act(nick, action, env));
        }
    }

    pub(super) fn reset_identity(&mut self) {
        self.with_chats(Chats::reset_identity);
    }

    pub(super) fn encryption_connected(&mut self) {
        self.with_chats(Chats::connected);
    }

    pub(super) fn encryption_disconnected(&mut self) {
        while self.give_up_on_oldest() {}
        self.pushed_parts.clear();
        self.chats.disconnected();
        self.flush_encryption();
    }

    pub(super) fn encryption_tick(&mut self) {
        self.with_chats(|chats, env| chats.expire(env));
    }

    fn with_chats<T>(&mut self, act: impl FnOnce(&mut Chats, &mut Env<'_>) -> T) -> T {
        let blocked = if self.phase != ConnectionPhase::Registered || self.link.halted {
            Some(EncryptionProblem::SessionLost)
        } else if self.missing_for([TAG]).is_some() {
            Some(EncryptionProblem::UnsupportedServer)
        } else {
            None
        };
        let mut env = Env {
            now_ms: self.monotonic_ms,
            casemapping: self.isupport.casemapping(),
            random: self.random.as_mut(),
            blocked,
        };
        let result = act(&mut self.chats, &mut env);
        self.flush_encryption();
        result
    }

    fn flush_encryption(&mut self) {
        for output in self.chats.drain() {
            match output {
                Output::Send { nick, values } => self.send_frames("TAGMSG", &nick, &values, &[]),
                Output::Changed {
                    nick,
                    state,
                    safety_number,
                } => self.events.push_back(Event::EncryptionChanged {
                    nick,
                    state,
                    safety_number,
                }),
                Output::Lost { nick } => {
                    let source = MessageSource::parse(&nick);
                    let line = RawMessage::new("PRIVMSG", [self.nick(), ""]);
                    self.show(line, source, MessageEncryption::Unreadable);
                }
                Output::KeysRejected(reason) => {
                    self.events.push_back(Event::KeysRejected { reason });
                }
            }
        }
    }

    /// Put frames on the wire. The last one carries the tags, since its id is the message's.
    fn send_frames(&mut self, command: &str, nick: &str, values: &[String], tags: &[MessageTag]) {
        for (index, value) in values.iter().enumerate() {
            let mut line = RawMessage::new(command, [nick]);
            if command != "TAGMSG" {
                line.params.push(BODY_MARKER.to_string());
            }
            line.tags.set(MessageTag::new(TAG, value.clone()));
            if index + 1 == values.len() {
                for tag in tags {
                    line.tags.set(tag.clone());
                }
            }
            self.write_counted(&line, self.proof() != Proof::Pong);
        }
    }

    pub(super) fn is_withheld(&self, target: &str) -> bool {
        let casemapping = self.isupport.casemapping();
        self.person_in(target)
            .is_some_and(|nick| self.chats.is_withheld(nick, casemapping))
    }

    pub(super) fn is_private(&self, target: &str, options: &SendOptions) -> bool {
        options.file.is_some() || self.is_withheld(target)
    }

    /// What we keep about a message to this target, and `None` when it may leave as it is.
    fn private_side(&self, target: &str, options: &SendOptions) -> Option<Private> {
        self.is_private(target, options).then(|| Private {
            file: options.file.clone(),
            frames: Vec::new(),
        })
    }

    /// Keep what we need to know about the message we just queued, when it is private.
    pub(super) fn mark_private(&mut self, target: &str, options: &SendOptions) {
        let private = self.private_side(target, options);
        self.sending.set_private(private);
    }

    /// Encrypt or refuse a line the host wrote itself, when the chat it is for asks for that.
    ///
    /// `None` means that it may go as it is, and otherwise the answer is whether something was
    /// sent.
    pub(super) fn send_privately(&mut self, line: &RawMessage) -> Option<bool> {
        match self.gate(line, None) {
            Gate::Open => None,
            Gate::Changed(is_out) => Some(is_out),
            Gate::Sealed(sealed) => {
                self.keep(sealed);
                Some(true)
            }
            Gate::Withheld(withheld) => {
                self.hand_back(withheld);
                Some(false)
            }
        }
    }

    /// Encrypt or refuse a line of text for somebody whose chat is encrypted. A file goes in the
    /// place of the line, which then holds its caption.
    ///
    /// Everything a user says passes through here on its way out.
    pub(super) fn gate(&mut self, line: &RawMessage, file: Option<&EncryptedFile>) -> Gate {
        if let Some(file) = file {
            return self.seal_file(line, file);
        }
        match self.seal_line(line) {
            Some(Gate::Open) | None => {}
            Some(decided) => return decided,
        }
        // a space inside a parameter gives the server another target than the one we just read
        match RawMessage::parse(&line.to_string()) {
            Ok(as_sent) if as_sent != *line => self.seal_line(&as_sent).unwrap_or(Gate::Open),
            _ => Gate::Open,
        }
    }

    fn names_encrypted(&self, targets: &str) -> bool {
        self.encrypted_in(targets).is_some()
    }

    /// The first of a list of targets whose chat is encrypted.
    fn encrypted_in<'a>(&self, targets: &'a str) -> Option<&'a str> {
        names_in(targets).find(|target| self.is_withheld(target))
    }

    /// The reason for a deletion can quote what only its reader may read.
    pub(super) fn without_reason(&self, mut line: RawMessage) -> RawMessage {
        let target = line.param(0).unwrap_or_default();
        if line.is("REDACT") && self.names_encrypted(target) {
            line.params.truncate(2);
        }
        line
    }

    fn seal_line(&mut self, line: &RawMessage) -> Option<Gate> {
        let command = line.command.to_ascii_uppercase();
        let (targets, text) = match command.as_str() {
            "PRIVMSG" | "NOTICE" => (line.param(0)?, line.param(1)),
            "CPRIVMSG" | "CNOTICE" => (line.param(0)?, line.param(2)),
            // a multiline message names its target once, in the line that opens the batch
            "BATCH" => (line.param(2)?, None),
            #[cfg(feature = "obby")]
            "TAGMSG" if line.tag(crate::extensions::BOT_COMMAND_TAG).is_some() => {
                let target = line.param(0)?;
                let reason = WithheldReason::NotEncryptable;
                return (self.names_encrypted(target))
                    .then(|| Gate::Withheld(Withheld::new(target, "", reason)));
            }
            "TAGMSG" => {
                let is_typing = TYPING_TAGS.iter().any(|tag| line.tag(tag).is_some());
                return (is_typing && self.names_encrypted(line.param(0)?))
                    .then_some(Gate::Changed(false));
            }
            "MEMO" | "MEMOSERV" | "MS" => return self.seal_memo(line),
            "REDACT" => {
                let without_reason = self.without_reason(line.clone());
                return (without_reason != *line)
                    .then(|| Gate::Changed(self.send_line(&without_reason)));
            }
            _ => return None,
        };
        let target = self.encrypted_in(targets)?;
        let nick = self.person_in(target)?.to_string();
        let text = text.unwrap_or_default();
        let is_plain_message =
            command == "PRIVMSG" && !targets.contains(',') && line.tag("batch").is_none();
        let body = if is_plain_message {
            Body::Text(text)
        } else {
            Body::Other
        };
        Some(self.seal(&nick, body, text, line, MessageEncryption::Encrypted))
    }

    /// A memo names its reader inside the text, where the services read it.
    fn seal_memo(&mut self, line: &RawMessage) -> Option<Gate> {
        let words = line.params.join(" ");
        let (verb, rest) = words.trim_start().split_once(' ')?;
        let (nicks, text) = rest.trim_start().split_once(' ')?;
        if !verb.to_ascii_uppercase().ends_with("SEND") {
            return None;
        }
        let nick = self.encrypted_in(nicks)?;
        Some(self.seal(nick, Body::Other, text, line, MessageEncryption::Encrypted))
    }

    fn seal_file(&mut self, line: &RawMessage, file: &EncryptedFile) -> Gate {
        let target = line.param(0).unwrap_or_default();
        let text = line.param(1).unwrap_or_default();
        let (Some(nick), true) = (self.person_in(target), line.is("PRIVMSG")) else {
            let reason = WithheldReason::NotEncryptable;
            return Gate::Withheld(Withheld::new(target, text, reason));
        };
        let caption = Some(text).filter(|text| !text.is_empty());
        let encryption = MessageEncryption::File { file: file.clone() };
        self.seal(nick, Body::File(file, caption), text, line, encryption)
    }

    fn seal(
        &mut self,
        nick: &str,
        body: Body<'_>,
        text: &str,
        line: &RawMessage,
        encryption: MessageEncryption,
    ) -> Gate {
        let values = match self.with_chats(|chats, env| chats.seal(nick, body, env)) {
            Ok(values) => values,
            Err(reason) => return Gate::Withheld(Withheld::new(nick, text, reason)),
        };
        let tags: Vec<MessageTag> = line
            .tags
            .iter()
            .filter(|tag| stays_readable(tag))
            .cloned()
            .collect();
        self.send_frames("PRIVMSG", nick, &values, &tags);
        Gate::Sealed(Sealed {
            nick: nick.to_string(),
            value: values.into_iter().next_back().unwrap_or_default(),
            text: text.into(),
            tags,
            encryption,
        })
    }

    fn hand_back(&mut self, withheld: Withheld) {
        self.events.push_back(Event::MessageWithheld {
            nick: withheld.nick,
            text: withheld.text,
            reason: withheld.reason,
        });
    }

    /// Remember an encrypted message until its echo, or until it leaves when none is coming.
    fn keep(&mut self, sent: Sealed) {
        if self.awaited.len() >= MAX_AWAITED {
            self.give_up_on_oldest();
        }
        self.awaited.push_back(sent);
    }

    /// Show the message this line carries, when the server will not echo it.
    pub(super) fn show_unechoed(&mut self, line: &[u8]) {
        let is_it = |sent: &Sealed| String::from_utf8_lossy(line).contains(&sent.value);
        if self.caps.has("echo-message") || !self.awaited.front().is_some_and(is_it) {
            return;
        }
        let Some(sent) = self.awaited.pop_front() else {
            return;
        };
        let mut line = RawMessage::new("PRIVMSG", [sent.nick.as_str(), sent.text.expose()]);
        for tag in sent.tags {
            line.tags.set(tag);
        }
        let us = MessageSource::parse(self.nick());
        self.show(line, us, sent.encryption);
    }

    /// Hand the text back to the host when the server is no longer expected to return it.
    fn give_up_on_oldest(&mut self) -> bool {
        let Some(sent) = self.awaited.pop_front() else {
            return false;
        };
        let reason = WithheldReason::Unconfirmed;
        self.hand_back(Withheld::new(&sent.nick, sent.text.expose(), reason));
        true
    }

    /// Put a message into the conversation that never arrived as a line of its own.
    fn show(&mut self, mut line: RawMessage, from: MessageSource, encryption: MessageEncryption) {
        line.source = Some(from);
        self.reading = Some(encryption);
        self.fold(&line, None);
    }

    /// Turn a line somebody encrypted into the one they wrote.
    ///
    /// `replayed` is the chat whose history it came with. `None` means the line was a frame that
    /// has nothing to show.
    pub(super) fn open_private<'a>(
        &mut self,
        line: &'a RawMessage,
        replayed: Option<&str>,
    ) -> Option<Cow<'a, RawMessage>> {
        self.reading = None;
        let historical = replayed.is_some();
        if line.is("NICK") && !historical {
            self.follow_nick(line);
        }
        if line.is("JOIN") && !historical {
            self.lose_sight();
        }
        let carrier = match line.command.to_ascii_uppercase().as_str() {
            "PRIVMSG" | "NOTICE" => Carrier::Message,
            "TAGMSG" => Carrier::Control,
            _ => return Some(Cow::Borrowed(line)),
        };
        let (Some(target), Some(source)) = (line.param(0), line.source.as_ref()) else {
            return Some(Cow::Borrowed(line));
        };
        let Some(target) = self.person_in(target) else {
            return Some(Cow::Borrowed(line));
        };
        let own = self.isupport.casemapping().eq(&source.name, self.nick());
        let nick = if own { target } else { source.name.as_str() };

        let is_frame = carrier == Carrier::Control || line.param(1) == Some(BODY_MARKER);
        let opened = match line.tag(TAG).filter(|_| is_frame) {
            Some(value) if own => self.open_echo(nick, value),
            Some(value) => {
                self.join_pushed(replayed.unwrap_or(nick), line);
                self.with_chats(|chats, env| chats.receive(nick, value, carrier, historical, env))
            }
            // a bouncer that replays its own buffer can lose the tag, and then only this is left
            None if line.param(1) == Some(BODY_MARKER) => Opened::Unreadable,
            None => {
                let claims_a_frame = line.tag(TAG).is_some();
                if carrier == Carrier::Message
                    && (claims_a_frame || self.is_withheld(replayed.unwrap_or(nick)))
                {
                    self.reading = Some(MessageEncryption::Unprotected);
                }
                return Some(Cow::Borrowed(line));
            }
        };
        let (text, encryption) = match opened {
            Opened::Nothing => return None,
            Opened::Text(text) => (text, MessageEncryption::Encrypted),
            Opened::File(file, caption) => (caption, MessageEncryption::File { file }),
            Opened::Unreadable => (String::new(), MessageEncryption::Unreadable),
        };
        Some(Cow::Owned(self.read_as(line, text, encryption)))
    }

    /// The same for a message that a push brought, whose text stays closed.
    ///
    /// The key of a message opens it once, and the server's own copy needs it.
    pub(super) fn close_pushed<'a>(
        &mut self,
        line: &'a mut RawMessage,
    ) -> Option<Cow<'a, RawMessage>> {
        if line.param(1) == Some(BODY_MARKER) {
            line.tags.remove(TAG);
        }
        self.open_private(line, None)
    }

    /// The same for a line of a page of history, which `rest` of the page follows.
    ///
    /// The other half of a long message can lie in another page or nowhere, so what this page holds
    /// of it shows as one message we cannot read.
    pub(super) fn open_replayed<'a>(
        &mut self,
        chat: &str,
        line: &'a RawMessage,
        rest: &[RawMessage],
    ) -> Option<Cow<'a, RawMessage>> {
        let opened = self.open_private(line, Some(chat));
        let id = fragment_of_theirs(line, self.nick());
        if opened.is_some() || id.is_none() {
            return opened;
        }
        let is_same = |later: &RawMessage| {
            later.source == line.source && fragment_of_theirs(later, self.nick()) == id
        };
        if rest.iter().any(is_same) {
            return None;
        }
        let lost = MessageEncryption::Unreadable;
        Some(Cow::Owned(self.read_as(line, String::new(), lost)))
    }

    /// A push says nothing about which lines are one long message, so it can have left a row for each.
    /// Hold one for all of them under the id of the newest, which the whole message gets.
    fn join_pushed(&mut self, chat: &str, line: &RawMessage) {
        let key = self.isupport.fold(chat);
        let Some(msgid) = line.tag("msgid") else {
            return;
        };
        let is_pushed = |log: &MessageLog| log.get(msgid).is_some_and(|held| held.pushed);
        if self.pushed_parts.is_empty() && !self.model.log(&key).is_some_and(is_pushed) {
            return;
        }
        let Some(id) = fragment_of_theirs(line, self.nick()) else {
            return;
        };
        let part = (key, id);
        let name = session::name_of(&self.context(None), chat);
        let Some(mut held) = self.model.chat_mut(&part.0) else {
            return;
        };
        let first = self.pushed_parts.get(&part);
        let joined = first.and_then(|first| held.join_parts(&name, first, msgid));
        if first.is_some() || is_pushed(held.log) {
            self.pushed_parts.insert(part, msgid.to_string());
        }
        self.events
            .extend(joined.map(|change| Event::ModelChanged { change }));
    }

    fn read_as(
        &mut self,
        line: &RawMessage,
        text: String,
        encryption: MessageEncryption,
    ) -> RawMessage {
        self.reading = Some(encryption);
        let mut readable = line.clone();
        readable.tags.remove(TAG);
        readable.params.truncate(1);
        readable.params.push(text);
        readable
    }

    /// Our own message as the server returned it, with the text we kept from sending it.
    fn open_echo(&mut self, nick: &str, value: &str) -> Opened {
        let casemapping = self.isupport.casemapping();
        let part = self.sending.sealed_as(&casemapping.fold(nick), value);
        if let Some((text, encryption)) = part {
            return opened_as(text, encryption);
        }
        let is_it = |sent: &Sealed| sent.value == value && casemapping.eq(&sent.nick, nick);
        match self
            .awaited
            .iter()
            .position(is_it)
            .and_then(|index| self.awaited.remove(index))
        {
            Some(sent) => opened_as(sent.text.expose(), sent.encryption),
            None => self
                .chats
                .receive_own(nick, value, self.monotonic_ms, casemapping),
        }
    }

    /// Note who shares no channel with us at this moment.
    pub(super) fn lose_sight(&mut self) {
        let is_unseen = |nick: &str| !self.model.shares_channel(&self.isupport.fold(nick));
        self.chats.lose_sight(is_unseen);
    }

    fn follow_nick(&mut self, line: &RawMessage) {
        let (Some(from), Some(to)) = (line.source.as_ref(), line.param(0)) else {
            return;
        };
        let casemapping = self.isupport.casemapping();
        let is_us = casemapping.eq(&from.name, self.nick());
        let is_taken = self.model.conversation(&self.isupport.fold(to)).is_some();
        self.with_chats(|chats, env| match is_us {
            false => chats.renamed(&from.name, to, is_taken, env),
            true if casemapping.eq(&from.name, to) => {}
            true => chats.renamed_ourselves(env),
        });
    }
}

fn opened_as(text: &str, encryption: MessageEncryption) -> Opened {
    match encryption {
        MessageEncryption::File { file } => Opened::File(file, text.into()),
        _ => Opened::Text(text.into()),
    }
}

/// Which message of somebody else this line carries a part of, when it takes more than one line.
fn fragment_of_theirs(line: &RawMessage, our_nick: &str) -> Option<String> {
    let is_message = line.is("PRIVMSG") && line.param(1) == Some(BODY_MARKER);
    let is_ours = line
        .source
        .as_ref()
        .is_none_or(|source| source.name == our_nick);
    line.tag(TAG)
        .filter(|_| is_message && !is_ours)
        .and_then(fragment_id)
}
