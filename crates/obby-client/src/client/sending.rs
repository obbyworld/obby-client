//! Sending a message and finding out how it ended.
//!
//! A message goes out as one or more parts, each a line or a `draft/multiline` batch, and each part
//! waits for the server to say what became of it. How it says so depends on what it supports: a
//! label on the echo or on an `ACK`, an unlabelled echo, or nothing at all, and then the answer to a
//! `PING` sent right behind the message tells us the server got that far without complaining.
//!
//! A command with an id ends the same way: by the label on its reply, or else by the answer to a
//! `PING` behind it, when no refusal before that named what the command is about.
//!
//! A server that answers each message and stays silent about one gets the same `PING` later. Only
//! when it answers that first do we know the message will never arrive.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{
    CaseFolded, Isupport, MAX_CLIENT_TAG_BYTES, MAX_LINE_BYTES, MessageTag, RawMessage,
};

use super::abilities::{REACT, UNREACT};
use super::compose::{BatchLimits, Piece, batches, cut, joined, lines_of};
#[cfg(feature = "e2ee")]
use super::encryption::{Gate, Private, private_parts, stays_readable};
use super::inbound::refused_join;
use super::nick::NICK_REFUSALS;
use super::pacing::{Lane, Paced, Ticket};
use super::{Client, Event, Refusal, checks};
use crate::command::{Command, SendKind, SendOptions};
use crate::timer::{ANSWER_TIMEOUT_MS, Deadline};

/// Why a message did not arrive, or a page of history or a list of channels did not come.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum SendFailure {
    /// The server said no.
    Refused {
        /// Its code, a numeric such as `404` or a word such as `MULTILINE_MAX_LINES`. It is `NOTICE`
        /// when the server only wrote us a sentence.
        code: String,
        /// Its explanation.
        text: String,
    },
    /// The server cannot do this.
    MissingCapability {
        /// The capability it would need, or the client tag that the server drops, such as
        /// `+draft/reply`.
        capability: String,
    },
    /// Part of what we were asked to send is something no server takes.
    Invalid {
        /// Which argument.
        argument: String,
    },
    /// It carries a password, and the link is not encrypted.
    InsecureLink,
    /// We wrote it and never heard what became of it. A message may have arrived, so ask before
    /// you send it again.
    Unanswered,
    /// We are not connected, or the server has not let us in yet. A message never left, so it is safe
    /// to send again.
    Disconnected,
    /// The command does not fit in one line. A long message goes out in several.
    TooLong,
    /// The chat is encrypted and this could not be, so none of it left as plain text.
    #[cfg(feature = "e2ee")]
    Withheld {
        /// Why.
        reason: crate::e2ee::WithheldReason,
    },
}

/// Why a command with an id never left. The rest of the reasons are of commands that have none.
impl TryFrom<Refusal> for SendFailure {
    type Error = Refusal;

    fn try_from(refusal: Refusal) -> Result<Self, Refusal> {
        match refusal {
            Refusal::Disconnected => Ok(Self::Disconnected),
            Refusal::NotOffered { capability } => Ok(Self::MissingCapability { capability }),
            Refusal::Invalid { argument } => Ok(Self::Invalid { argument }),
            Refusal::TooLong => Ok(Self::TooLong),
            Refusal::InsecureLink => Ok(Self::InsecureLink),
            #[cfg(feature = "obby")]
            refusal @ (Refusal::UnknownBotCommand | Refusal::BotOption { .. }) => Err(refusal),
            #[cfg(feature = "e2ee")]
            refusal @ Refusal::KeysUnavailable => Err(refusal),
        }
    }
}

/// How long names may be when the server does not say: a username, and a host by RFC 1123.
const DEFAULT_USER_BYTES: usize = 11;
const DEFAULT_HOST_BYTES: usize = 63;

/// The least room for text we assume a line has.
const MIN_TEXT_BYTES: usize = 64;

const CONCAT_TAG: &str = "draft/multiline-concat";

const PING_PREFIX: &str = "obby-sent-";

/// The refusals of a message that name nobody.
const NAMELESS_REFUSALS: [&str; 3] = ["411", "412", "417"];

/// The refusals of a message that name the chat it was for. Every other error that names one is
/// about something else we did there.
const NAMED_REFUSALS: [&str; 18] = [
    "401", // no such nick
    "403", // no such channel
    "404", // the channel takes nothing from us
    "407", // too many targets
    "408", // no colours there, or no such service
    "413", // no top level domain in a mask
    "414", // a wildcard in the top level domain
    "415", // a bad mask
    "439", // too many new targets too fast
    "440", // services are down
    "477", // only for people with an account
    "486", // they only hear people with an account
    "487", // only the network's own services
    "489", // only over a secure link, or with a voice
    "492", // no CTCP
    "505", // they hear nobody
    "531", // they do not want to hear us
    "716", // they only hear who they accept
];

/// Only operators may do that, which is about a message when it was for a rank such as `@#channel`.
const NOT_OPERATOR: &str = "482";

/// Our login as an operator, and the numeric that says it worked.
const OPERATOR_LOGIN: &str = "OPER";
const NOW_OPERATOR: &str = "381";

/// What an operator does with a bot. The server announces the bot again once it did.
#[cfg(feature = "obby")]
pub(super) const BOT_CHANGE: &str = "PUSHBOT";

/// The refusals of an operator login that name nothing: a wrong password, and nobody by this name who
/// may log in from here.
const OPERATOR_REFUSALS: [&str; 2] = ["464", "491"];

/// What tells us that the server took a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Proof {
    /// The server sends back everything we say.
    Echo,
    /// The server answers everything we label.
    Answer,
    /// The same for a command that is no message. The answer itself changes the model.
    Reply,
    /// The server does neither, and we go by its answer to the `PING` behind the message.
    Pong,
    /// The same for a command that is no message.
    CommandPong,
}

/// One line or one batch of a message.
#[derive(Debug)]
struct Part {
    /// The label its reply will carry, when the server labels replies.
    label: Option<String>,
    /// This part as everybody else gets it.
    echo: RawMessage,
    is_batch: bool,
    is_sent: bool,
    /// How long it was on the wire.
    bytes: usize,
    is_done: bool,
    /// We asked who its reader is behind it, so the server refuses this one first.
    is_before_whois: bool,
    /// What the server wrote in the place of the line that says a command is done.
    notice: Option<String>,
}

impl Part {
    fn new(label: Option<String>, echo: RawMessage, is_batch: bool) -> Self {
        Self {
            label,
            echo,
            is_batch,
            is_sent: false,
            bytes: 0,
            is_done: false,
            is_before_whois: false,
            notice: None,
        }
    }

    /// Whether this line of a reply says that the server did our command. Nothing for a command that
    /// is done with any reply that holds no refusal.
    fn is_done_by(&self, line: &RawMessage) -> Option<bool> {
        match self.echo.command.as_str() {
            OPERATOR_LOGIN => Some(line.is(NOW_OPERATOR)),
            #[cfg(feature = "obby")]
            BOT_CHANGE => Some(line.tags.contains(crate::extensions::BOT_INFO_TAG)),
            _ => None,
        }
    }

    /// Whether a refusal without a label is of this command: it names the command, or first the
    /// channel, the person or the mode the command is about, and no other channel.
    fn is_command_refused_by(&self, message: &RawMessage, isupport: &Isupport) -> bool {
        let is_of_a_message = message.is("404");
        let is_of_a_nick = NICK_REFUSALS.contains(&message.command.as_str());
        let is_of_a_join = refused_join(message).is_some() && !message.is("403");
        // the last one is the text for people
        let Some((_, params)) = message.params.split_last() else {
            return false;
        };
        let (names, is_about_us) = if message.is("FAIL") {
            let command = message.param(0).unwrap_or_default();
            (params.get(2..), self.echo.is(command))
        } else {
            let names = params.get(1..);
            let first = names.and_then(<[String]>::first);
            (names, first.is_some_and(|name| self.names(name, isupport)))
        };
        let is_elsewhere = |name: &String| isupport.is_channel(name) && !self.names(name, isupport);
        is_about_us
            && !is_of_a_message
            && !is_of_a_nick
            && !is_of_a_join
            && !names.unwrap_or_default().iter().any(is_elsewhere)
    }

    fn names(&self, name: &str, isupport: &Isupport) -> bool {
        let modes = self.echo.param(1).filter(|_| self.echo.is("MODE"));
        let is_mode = name.len() == 1 && modes.is_some_and(|modes| modes.contains(name));
        let name = isupport.fold(name);
        // a word in a topic or in the reason of a kick names nobody, so we stop before it
        let before_text = match self.echo.command.as_str() {
            "TOPIC" => 1,
            "KICK" => 2,
            _ => usize::MAX,
        };
        let mut params = self.echo.params.iter().take(before_text);
        is_mode
            || isupport.fold(&self.echo.command) == name
            || params.any(|param| isupport.fold(param) == name)
    }
}

/// A message, a reaction, a deletion or a command the host wants to hear about, on its way out.
#[derive(Debug)]
struct Outgoing {
    /// The host's id for it.
    id: Option<u64>,
    serial: u64,
    target: CaseFolded,
    parts: Vec<Part>,
    proof: Proof,
    /// Set when only its reader may read it.
    #[cfg(feature = "e2ee")]
    private: Option<Private>,
    /// How long the server has for its next answer.
    deadline_ms: Option<u64>,
    /// The `PING` is out behind everything we sent of this.
    is_chased: bool,
    /// The host knows that this failed. We wait for the answers to the parts that went out, so that
    /// no later message gets them.
    is_over: bool,
    /// The host let go of the conversation, so this leaves no row in it.
    is_forgotten: bool,
}

impl Outgoing {
    /// The answer to the `PING` right behind it ends this.
    fn is_pinged(&self) -> bool {
        matches!(self.proof, Proof::Pong | Proof::CommandPong)
    }

    /// The `PING` behind this message. A server takes our lines in order, so once it answers this
    /// one it is done with every line before it. It counts the parts before it, because we may send
    /// more of them until the answer comes.
    fn ping(&self) -> RawMessage {
        let is_before = |part: &&Part| part.is_sent || self.is_pinged();
        let parts = self.parts.iter().filter(is_before).count();
        let token = alloc::format!("{PING_PREFIX}{}-{parts}", self.serial);
        RawMessage::new("PING", [token])
    }
}

/// Every message still waiting to hear how it ended, oldest first.
#[derive(Debug, Default)]
pub(super) struct Sending {
    outgoing: VecDeque<Outgoing>,
    next_serial: u64,
}

impl Sending {
    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.outgoing
            .iter()
            .filter_map(|send| send.deadline_ms)
            .min()
    }

    /// The first part of a message like this.
    fn part(&self, matches: impl Fn(&Outgoing, &Part) -> bool) -> Option<(usize, usize)> {
        let is_message = |send: &Outgoing| !matches!(send.proof, Proof::Reply | Proof::CommandPong);
        self.waiting(|send, part| is_message(send) && matches(send, part))
    }

    /// A `WHOIS` of this person goes out behind what we said to them.
    pub(super) fn note_whois(&mut self, who: &CaseFolded) {
        let sends = self.outgoing.iter_mut().filter(|send| send.target == *who);
        for part in sends.flat_map(|send| &mut send.parts) {
            part.is_before_whois = part.is_sent;
        }
    }

    /// True while a message to this person waits for its answer that the server got before a `WHOIS`
    /// of them.
    pub(super) fn is_before_whois(&self, who: &CaseFolded) -> bool {
        self.part(|send, part| part.is_before_whois && send.target == *who)
            .is_some()
    }

    fn waiting(&self, matches: impl Fn(&Outgoing, &Part) -> bool) -> Option<(usize, usize)> {
        self.outgoing.iter().enumerate().find_map(|(at, send)| {
            let part = send
                .parts
                .iter()
                .position(|part| part.is_sent && !part.is_done && matches(send, part))?;
            Some((at, part))
        })
    }

    /// The first part without an answer among this many of a message.
    fn before_ping(&self, serial: u64, parts: usize) -> Option<(usize, usize)> {
        let at = self
            .outgoing
            .iter()
            .position(|send| send.serial == serial)?;
        let mut before = self.outgoing.get(at)?.parts.iter().take(parts);
        let part = before.position(|part| part.is_sent && !part.is_done)?;
        Some((at, part))
    }

    /// True while the server has something of ours and has not said what became of it.
    pub(super) fn is_unanswered(&self) -> bool {
        self.waiting(|_, _| true).is_some()
    }

    /// How much the server has of ours that it will answer and did not answer yet.
    pub(super) fn unanswered_bytes(&self) -> usize {
        self.outgoing
            .iter()
            .filter(|send| send.proof != Proof::Pong)
            .flat_map(|send| &send.parts)
            .filter(|part| part.is_sent && !part.is_done)
            .map(|part| part.bytes)
            .sum()
    }

    /// The host's id for the message this part is of, while the host waits for it.
    fn id_at(&self, (at, _): (usize, usize)) -> Option<u64> {
        let send = self.outgoing.get(at)?;
        send.id.filter(|_| !send.is_over)
    }

    /// Keep what we said to somebody so far out of a conversation the host let go of. True when any
    /// of it still waits for its answer.
    pub(super) fn forget(&mut self, target: &CaseFolded) -> bool {
        let sends = self.outgoing.iter_mut();
        let mut is_waiting = false;
        for send in sends.filter(|send| send.target == *target) {
            send.is_forgotten = true;
            is_waiting = true;
        }
        is_waiting
    }

    fn labelled(&self, label: &str) -> Option<(usize, usize)> {
        self.waiting(|_, part| part.label.as_deref() == Some(label))
    }

    /// Our login as an operator, when the server puts no label on its answer. With labels an answer
    /// without one is for an `OPER` line that the host wrote itself.
    fn operator_login(&self) -> Option<(usize, usize)> {
        self.waiting(|_, part| part.label.is_none() && part.echo.is(OPERATOR_LOGIN))
    }

    /// The part an unlabelled echo answers, which is the oldest one that says the same.
    ///
    /// A server may take the formatting out of what it relays, so we compare without it. A reaction
    /// is all in its tags.
    fn echoed(&self, message: &RawMessage, isupport: &Isupport) -> Option<(usize, usize)> {
        let said = |message: &RawMessage| {
            let target = message.param(0).map(|name| isupport.fold(name));
            let text = obby_proto::strip_formatting(message.param(1).unwrap_or_default());
            let tag = |name: &&str| message.tag(name).map(ToString::to_string);
            let reaction: Vec<_> = REACT.iter().chain(UNREACT).map(tag).collect();
            (target, text.trim_end().to_string(), reaction)
        };
        let heard = said(message);
        self.part(|_, part| part.echo.is(&message.command) && said(&part.echo) == heard)
    }

    /// The part a refusal is about. One that is `taken` is about a JOIN or a WHOIS, and at most
    /// about a command as well.
    ///
    /// A server takes our lines in order, so of a message and a command it can be about, it is
    /// about the older one.
    fn refused(
        &self,
        message: &RawMessage,
        isupport: &Isupport,
        is_taken: bool,
    ) -> Option<(usize, usize)> {
        if let Some(label) = message.tag("label") {
            return self.labelled(label);
        }
        let code = message.command.as_str();
        let subject = match code {
            "FAIL" => message.param(0),
            "461" => message.param(1),
            _ => None,
        };
        if OPERATOR_REFUSALS.contains(&code) || subject == Some(OPERATOR_LOGIN) {
            return self.operator_login();
        }
        let command = self.waiting(|send, part| {
            send.proof == Proof::CommandPong && part.is_command_refused_by(message, isupport)
        });
        let said = (!is_taken).then(|| self.refused_message(message, isupport));
        command.into_iter().chain(said.flatten()).min()
    }

    /// The part of a message a refusal is about.
    ///
    /// A server that labels its replies still leaves the label off some refusals, so we fall back
    /// to the target it names, and for a refusal that names none to the oldest message.
    fn refused_message(&self, message: &RawMessage, isupport: &Isupport) -> Option<(usize, usize)> {
        let code = message.command.as_str();
        if message.is("FAIL") {
            let command = message.param(0)?;
            let is_ours = |part: &Part| match command {
                "BATCH" => part.is_batch,
                command => part.echo.is(command),
            };
            let context = message.params.get(2..).unwrap_or_default();
            self.part(|send, part| {
                is_ours(part)
                    && context
                        .iter()
                        .any(|name| chat_key(name, isupport) == send.target)
            })
            .or_else(|| self.part(|_, part| is_ours(part)))
        } else if NAMELESS_REFUSALS.contains(&code) {
            self.part(|_, _| true)
        } else {
            let named = chat_key(message.param(1)?, isupport);
            let to_rank = |part: &Part| {
                let target = part.echo.param(0).unwrap_or_default();
                target.starts_with(|c| isupport.is_statusmsg(c))
            };
            self.part(|send, part| {
                send.target == named
                    && (NAMED_REFUSALS.contains(&code) || code == NOT_OPERATOR && to_rank(part))
            })
        }
    }
}

/// The chat a target names. `@#channel` reaches the operators of `#channel`, and a refusal may name
/// either.
fn chat_key(target: &str, isupport: &Isupport) -> CaseFolded {
    isupport.fold(target.trim_start_matches(|c| isupport.is_statusmsg(c)))
}

/// The numerics that say no outside of the errors, which are the 400s and the 500s. One that finds a
/// mask on its list already, or gone from it, is no refusal, because the user has what they want.
const MORE_REFUSALS: [&str; 6] = ["263", "696", "716", "742", "972", "974"];

/// The code and the explanation of a line that says no.
pub(super) fn refusal(message: &RawMessage) -> Option<(String, String)> {
    let text = message.trailing().unwrap_or_default().to_string();
    if message.is("FAIL") {
        return Some((message.param(1)?.to_string(), text));
    }
    let code = message.command.as_str();
    let is_error = MORE_REFUSALS.contains(&code)
        || code.len() == 3
            && code.starts_with(['4', '5'])
            && code.bytes().all(|b| b.is_ascii_digit());
    is_error.then(|| (message.command.clone(), text))
}

impl Client {
    pub(super) fn send_message_with_id(
        &mut self,
        id: u64,
        target: &str,
        text: &str,
        options: &SendOptions,
    ) {
        match self.compose(target, text, options) {
            Ok(parts) => {
                self.queue_parts(Some(id), target, parts);
                #[cfg(feature = "e2ee")]
                self.mark_private(target, options);
                self.release_paced();
            }
            Err(reason) => self.events.push_back(Event::SendFailed { id, reason }),
        }
    }

    /// Send a reaction or a deletion. Where the server will not repeat it to us, we fold it ourselves
    /// once the server took it.
    pub(super) fn send_edit(&mut self, edit: Command) {
        let Some(line) = Self::wire(edit) else { return };
        if self.caps.has("echo-message") {
            self.send_line(&line);
            return;
        }
        let target = line.param(0).unwrap_or_default().to_string();
        #[cfg(feature = "e2ee")]
        let line = self.without_reason(line);
        self.queue_parts(
            None,
            &target,
            alloc::vec![(alloc::vec![line.clone()], line)],
        );
        self.release_paced();
    }

    /// Cut a message into the lines of each part, with what each part looks like to everybody else.
    fn compose(
        &self,
        target: &str,
        text: &str,
        options: &SendOptions,
    ) -> Result<Vec<(Vec<RawMessage>, RawMessage)>, SendFailure> {
        let invalid = |argument: &str| SendFailure::Invalid {
            argument: argument.to_string(),
        };
        if self.phase != super::ConnectionPhase::Registered {
            return Err(SendFailure::Disconnected);
        }
        #[cfg(feature = "e2ee")]
        if options.encrypted_only && !self.is_withheld(target) {
            return Err(SendFailure::Withheld {
                reason: crate::e2ee::WithheldReason::NotEncrypted,
            });
        }
        #[cfg(not(feature = "e2ee"))]
        if options.encrypted_only {
            return Err(invalid("encrypted_only"));
        }
        let lines = lines_of(text);
        #[cfg(feature = "e2ee")]
        let has_file = options.file.is_some();
        #[cfg(not(feature = "e2ee"))]
        let has_file = false;
        // a text between two \x01 would be a request to the other client
        if lines.is_empty() && !has_file || text.contains(['\0', '\u{1}']) {
            return Err(invalid("text"));
        }
        let tags = client_tags(options).ok_or_else(|| invalid("tags"))?;
        if let Some(missing) = self.missing_for(tags.iter().map(|tag| tag.key.as_str())) {
            return Err(SendFailure::MissingCapability {
                capability: missing.to_string(),
            });
        }

        let (command, open, close) = match options.kind {
            SendKind::Message => ("PRIVMSG", "", ""),
            SendKind::Notice => ("NOTICE", "", ""),
            SendKind::Action => ("PRIVMSG", "\u{1}ACTION ", "\u{1}"),
        };
        #[cfg(feature = "e2ee")]
        if has_file && options.kind != SendKind::Message {
            return Err(SendFailure::Withheld {
                reason: crate::e2ee::WithheldReason::NotEncryptable,
            });
        }
        #[cfg(feature = "e2ee")]
        let is_private = self.is_private(target, options);
        #[cfg(feature = "e2ee")]
        let tags: Vec<MessageTag> = tags
            .into_iter()
            .filter(|tag| !is_private || stays_readable(tag))
            .collect();
        let room = self.text_bytes(command, target) - open.len() - close.len();
        // a server refuses a CTCP in a batch, and relays a whisper line by line
        let can_batch = options.kind != SendKind::Action && options.context.is_none();
        let limits = self
            .caps
            .value("draft/multiline")
            .filter(|_| can_batch && self.caps.has("batch"))
            .and_then(BatchLimits::parse);

        let pieces: Vec<Vec<Piece>> = match limits {
            #[cfg(feature = "e2ee")]
            _ if is_private => private_parts(&lines, open.len() + close.len(), options),
            Some(limits) => batches(&lines, room, limits),
            None => lines
                .iter()
                .filter(|line| !line.trim().is_empty())
                .flat_map(|line| cut(line, room))
                .map(|piece| alloc::vec![piece])
                .collect(),
        };
        let parts = pieces.iter().enumerate().map(|(index, pieces)| {
            // a part that follows another one answers nobody
            let tags = tags
                .iter()
                .filter(|tag| index == 0 || !REPLY_TAGS.contains(&tag.key.as_str()));
            let mut echo = RawMessage::new(
                command,
                [
                    target.to_string(),
                    alloc::format!("{open}{}{close}", joined(pieces)),
                ],
            );
            tags.for_each(|tag| echo.tags.set(tag.clone()));
            let lines = match pieces.as_slice() {
                [_] => alloc::vec![echo.clone()],
                pieces => batch_of(command, target, pieces, &echo),
            };
            (lines, echo)
        });
        Ok(parts.collect())
    }

    /// How much text fits in one line once the server has put our full name in front of it.
    fn text_bytes(&self, command: &str, target: &str) -> usize {
        let limit = |token: &str| self.isupport.number(token).map(|limit| limit as usize);
        let me = self.model.person(&self.our_key());
        let user = me
            .and_then(|me| me.username.as_ref())
            .map(String::len)
            .or_else(|| limit("USERLEN"))
            .unwrap_or(DEFAULT_USER_BYTES);
        let host = me
            .and_then(|me| me.host.as_ref())
            .map(String::len)
            .or_else(|| limit("HOSTLEN"))
            .unwrap_or(DEFAULT_HOST_BYTES);
        let line = limit("LINELEN").unwrap_or(MAX_LINE_BYTES);
        let punctuation = ":!@   :\r\n".len();
        let around = [self.nick().len(), user, host, command.len(), target.len()]
            .into_iter()
            .fold(punctuation, usize::saturating_add);
        line.max(MAX_LINE_BYTES)
            .saturating_sub(around)
            .max(MIN_TEXT_BYTES)
    }

    /// What tells us about a message on this server.
    pub(super) fn proof(&self) -> Proof {
        if self.caps.has("echo-message") {
            Proof::Echo
        } else if self.caps.has("labeled-response") {
            Proof::Answer
        } else {
            Proof::Pong
        }
    }

    fn queue_parts(
        &mut self,
        id: Option<u64>,
        target: &str,
        parts: Vec<(Vec<RawMessage>, RawMessage)>,
    ) {
        let serial = self.sending.next_serial;
        self.sending.next_serial += 1;
        let proof = self.proof();
        self.join_before(target);
        let mut waiting = Vec::with_capacity(parts.len());
        for (index, (mut lines, echo)) in parts.into_iter().enumerate() {
            let label = self.next_label();
            if let (Some(label), Some(first)) = (&label, lines.first_mut()) {
                first.tags.set(MessageTag::new("label", label.clone()));
            }
            let is_batch = lines.len() > 1;
            self.pacer.queue(
                Lane::Send,
                Paced {
                    lines,
                    ticket: Some(Ticket::Part { serial, index }),
                    is_answered: proof != Proof::Pong,
                },
            );
            waiting.push(Part::new(label, echo, is_batch));
        }
        let send = Outgoing {
            id,
            serial,
            target: chat_key(target, &self.isupport),
            parts: waiting,
            proof,
            #[cfg(feature = "e2ee")]
            private: None,
            deadline_ms: None,
            is_chased: false,
            is_over: false,
            is_forgotten: false,
        };
        if proof == Proof::Pong {
            self.pacer.queue(Lane::Send, send.ping().into());
        }
        self.sending.outgoing.push_back(send);
    }

    /// Send a command, and wait for its answer when the host gave it an id.
    pub(super) fn send_wanted(&mut self, id: Option<u64>, mut line: RawMessage) {
        let Some(id) = id else {
            self.send_line(&line);
            return;
        };
        if !self.fits(&line) {
            let reason = SendFailure::TooLong;
            self.events.push_back(Event::SendFailed { id, reason });
            return;
        }
        let label = self.next_label();
        if let Some(label) = &label {
            line.tags.set(MessageTag::new("label", label.clone()));
        }
        let mut kept = RawMessage::new(&line.command, line.params.clone());
        // a login says in a line of its own that it worked
        let proof = if line.is(OPERATOR_LOGIN) {
            // the second one is the password
            kept.params.truncate(1);
            Proof::Reply
        } else if label.is_some() {
            Proof::Reply
        } else {
            Proof::CommandPong
        };
        let serial = self.sending.next_serial;
        self.sending.next_serial += 1;
        let send = Outgoing {
            id: Some(id),
            serial,
            target: chat_key(line.param(0).unwrap_or_default(), &self.isupport),
            parts: alloc::vec![Part::new(label, kept, false)],
            proof,
            #[cfg(feature = "e2ee")]
            private: None,
            deadline_ms: None,
            is_chased: false,
            is_over: false,
            is_forgotten: false,
        };
        let mut paced = Paced {
            ticket: Some(Ticket::Part { serial, index: 0 }),
            ..line.into()
        };
        if send.is_pinged() {
            paced.lines.push(send.ping());
        }
        self.sending.outgoing.push_back(send);
        if self.takes_command() {
            self.send_paced(&paced);
        } else {
            self.pacer.queue(Lane::Command, paced);
        }
    }

    /// When the next of what is waiting may go out. Who is in a channel waits until we have what we
    /// missed, because the server may only be about to tell us what there is to ask for.
    pub(super) fn paced_at(&self) -> Option<u64> {
        if self.pacer.next_lane()? >= Lane::Who && self.catching_up.is_asking() {
            return None;
        }
        self.pacer.next_at(self.sending.unanswered_bytes())
    }

    /// Send as much of what is waiting as the server has room for.
    pub(super) fn release_paced(&mut self) {
        while self.paced_at().is_some_and(|at| at <= self.monotonic_ms)
            && let Some(paced) = self.pacer.pop()
        {
            self.send_paced(&paced);
        }
    }

    /// Write lines whose turn it is, and give the server its time to answer them.
    fn send_paced(&mut self, paced: &Paced) {
        let before = self.outbox.len();
        let is_out = self.release(paced);
        let bytes = self.outbox.iter().skip(before).map(Vec::len).sum();
        let deadline_ms = self.monotonic_ms.saturating_add(ANSWER_TIMEOUT_MS);
        match paced.ticket {
            Some(Ticket::Part { serial, index }) => {
                let is_out = is_out.map(|()| bytes);
                self.part_went_out(serial, index, is_out, deadline_ms);
            }
            Some(Ticket::History { serial }) => {
                let spent = self.pacer.spent();
                self.history.went_out(serial, deadline_ms, spent);
            }
            None => paced
                .lines
                .iter()
                .for_each(|line| self.command_went_out(line)),
        }
    }

    /// Give the server its time to answer from now on, when this line waited its turn.
    fn command_went_out(&mut self, line: &RawMessage) {
        if line.is("JOIN") || line.is("PART") {
            for channel in line.param(0).unwrap_or_default().split(',') {
                let channel = self.isupport.fold(channel);
                (self.pending_joins).went_out(&channel, line.is("JOIN"), self.monotonic_ms);
            }
        } else if line.is("LIST") && self.timers.is_set(&Deadline::ChannelList) {
            self.await_channel_list(self.monotonic_ms);
        }
    }

    /// Join a channel now that the user wants something there.
    pub(super) fn join_before(&mut self, target: &str) {
        let key = chat_key(target, &self.isupport);
        self.pacer
            .join_first(|channel| self.isupport.fold(channel) == key);
    }

    /// True while something we say in one of these chats waits its turn.
    pub(super) fn has_more_to_say(&self, targets: &str) -> bool {
        let keys = targets
            .split(',')
            .map(|name| chat_key(name, &self.isupport));
        let keys: Vec<_> = keys.collect();
        self.pacer
            .is_sending(|said| keys.contains(&chat_key(said, &self.isupport)))
    }

    /// Write lines that waited their turn, up to the first one that cannot go.
    fn release(&mut self, paced: &Paced) -> Result<(), SendFailure> {
        for line in &paced.lines {
            #[cfg(feature = "e2ee")]
            if self.release_private(line, paced.ticket)? {
                continue;
            }
            if !self.write_counted(line, paced.is_answered) {
                let argument = "text".to_string();
                return Err(SendFailure::Invalid { argument });
            }
        }
        Ok(())
    }

    fn part_went_out(
        &mut self,
        serial: u64,
        index: usize,
        is_out: Result<usize, SendFailure>,
        deadline_ms: u64,
    ) {
        let is_it = |send: &Outgoing| send.serial == serial;
        let Some(at) = self.sending.outgoing.iter().position(is_it) else {
            return;
        };
        let bytes = match is_out {
            Ok(bytes) => bytes,
            Err(reason) => return self.fail_send(at, reason),
        };
        if let Some(send) = self.sending.outgoing.get_mut(at) {
            send.deadline_ms = Some(deadline_ms);
            send.is_chased = send.is_pinged();
            if let Some(part) = send.parts.get_mut(index) {
                part.is_sent = true;
                part.bytes = bytes;
                let line = part.echo.clone();
                self.keep_forgotten((at, index), &line);
            }
        }
    }

    /// Fail what this line refuses. True for a message, and then the host hears about it as the end
    /// of that message. It hears the refusal of a reaction or a deletion as the server put it, and
    /// what else a server refuses of a command.
    pub(super) fn settle_refused(&mut self, message: &RawMessage, is_taken: bool) -> bool {
        let Some((code, text)) = refusal(message) else {
            return false;
        };
        let Some(found) = self.sending.refused(message, &self.isupport, is_taken) else {
            return false;
        };
        let send = self.sending.outgoing.get(found.0);
        let is_message = send.is_some_and(|send| send.id.is_some());
        // more refusals of the same command can follow, up to the answer to our `PING`
        let has_more = send.is_some_and(|send| send.proof == Proof::CommandPong);
        let is_repeated = has_more && self.sending.id_at(found).is_none();
        self.give_up(found.0, SendFailure::Refused { code, text });
        if !has_more {
            self.finish_part(found);
        }
        is_message && !is_repeated
    }

    /// Tell the host that this message failed, and keep the parts the server still has.
    fn give_up(&mut self, at: usize, reason: SendFailure) {
        let Some(send) = self.sending.outgoing.get_mut(at) else {
            return;
        };
        if let Some(id) = send.id.filter(|_| !send.is_over) {
            self.events.push_back(Event::SendFailed { id, reason });
        }
        self.pacer.forget_send(send.serial, None);
        send.parts.retain(|part| part.is_sent);
        send.is_over = true;
    }

    /// Fold a line into the model and settle the part of a message it answers.
    pub(super) fn fold_and_settle(&mut self, message: &RawMessage) {
        let is_echo = ["PRIVMSG", "NOTICE", "TAGMSG", "REDACT"]
            .iter()
            .any(|command| message.is(command))
            && message
                .source
                .as_ref()
                .is_some_and(|source| self.isupport.fold(&source.name) == self.our_key());
        let label = message.tag("label");
        let echoed = match label {
            _ if !is_echo => None,
            Some(label) => self.sending.labelled(label),
            None => self.sending.echoed(message, &self.isupport),
        };
        if let Some(found) = echoed {
            if !self.keep_forgotten(found, message) {
                self.fold(message, self.sending.id_at(found));
            }
            self.finish_part(found);
            return;
        }
        self.fold(message, None);
        // a reply of several lines settles when its batch closes
        if let Some(label) = label.filter(|_| !message.tags.contains("batch")) {
            self.settle_label(label);
        }
    }

    /// Settle a command by the one line that says it is done, and keep what the server writes in its
    /// place.
    pub(super) fn note_reply(&mut self, line: &RawMessage) {
        let label = line.tag("label");
        let found = match label {
            Some(label) => self.sending.labelled(label),
            None => self.sending.operator_login(),
        };
        let Some(found) = found else { return };
        let send = self.sending.outgoing.get_mut(found.0);
        let Some(part) = send.and_then(|send| send.parts.get_mut(found.1)) else {
            return;
        };
        match part.is_done_by(line) {
            Some(true) => self.finish_part(found),
            Some(false) if label.is_some() && line.is("NOTICE") => {
                let text = line.trailing().unwrap_or_default();
                part.notice.get_or_insert_with(|| text.to_string());
            }
            _ => {}
        }
    }

    /// The reply to a command with an id is complete, and it held no refusal.
    pub(super) fn settle_command(&mut self, label: &str) {
        let proof = |at: usize| self.sending.outgoing.get(at).map(|send| send.proof);
        let found = self.sending.labelled(label);
        if let Some(found) = found.filter(|found| proof(found.0) == Some(Proof::Reply)) {
            let send = self.sending.outgoing.get(found.0);
            let part = send.and_then(|send| send.parts.get(found.1));
            if let Some(text) = part.and_then(|part| part.notice.clone()) {
                let code = "NOTICE".to_string();
                self.give_up(found.0, SendFailure::Refused { code, text });
            }
            self.finish_part(found);
        }
    }

    /// The reply to a labelled message is complete, and it held neither an echo nor a refusal.
    pub(super) fn settle_label(&mut self, label: &str) {
        let Some(found) = self.sending.labelled(label) else {
            return;
        };
        match self.sending.outgoing.get(found.0).map(|send| send.proof) {
            Some(Proof::Echo) => self.fail_send(found.0, SendFailure::Unanswered),
            Some(Proof::Reply) => {}
            _ => self.record_part(found),
        }
    }

    /// The server answered the `PING` behind a message, so it is done with everything before it.
    pub(super) fn settle_pong(&mut self, token: &str) {
        self.settle_catch_up(token);
        let numbers = token.strip_prefix(PING_PREFIX);
        let Some((serial, parts)) = numbers.and_then(|numbers| numbers.split_once('-')) else {
            return;
        };
        let (Ok(serial), Ok(parts)) = (serial.parse::<u64>(), parts.parse()) else {
            return;
        };
        while let Some(found) = self.sending.before_ping(serial, parts) {
            let send = self.sending.outgoing.get(found.0);
            let proof = send.filter(|send| !send.is_over).map(|send| send.proof);
            match proof {
                Some(Proof::Pong) => self.record_part(found),
                Some(Proof::CommandPong) => self.finish_part(found),
                _ => {
                    self.give_up(found.0, SendFailure::Unanswered);
                    self.finish_part(found);
                }
            }
        }
    }

    pub(super) fn our_key(&self) -> CaseFolded {
        self.isupport.fold(self.nick())
    }

    /// Leave a message that arrived out of the conversation the host let go of. False when the host
    /// still has the conversation.
    fn keep_forgotten(&mut self, (at, _): (usize, usize), echo: &RawMessage) -> bool {
        let send = self.sending.outgoing.get(at);
        let Some(target) = send.and_then(|send| send.is_forgotten.then(|| send.target.clone()))
        else {
            return false;
        };
        let said_ms = self.context(None).stamp(echo);
        let nick = echo.param(0).unwrap_or_default();
        self.model.forget_until(target, nick, said_ms);
        true
    }

    /// Put a part that arrived in its chat ourselves, because no echo will.
    fn record_part(&mut self, found: (usize, usize)) {
        let send = self.sending.outgoing.get(found.0);
        let part = send.and_then(|send| send.parts.get(found.1));
        if let Some(mut echo) = part.map(|part| part.echo.clone())
            && !self.keep_forgotten(found, &echo)
        {
            // our nick may have changed since we wrote it
            echo.source = Some(obby_proto::MessageSource {
                name: self.nick().to_string(),
                user: None,
                host: None,
            });
            #[cfg(feature = "e2ee")]
            {
                let send = self.sending.outgoing.get(found.0);
                self.reading = send
                    .and_then(|send| send.private.as_ref())
                    .map(|private| private.encryption_of(found.1));
            }
            self.fold(&echo, self.sending.id_at(found));
        }
        self.finish_part(found);
    }

    /// Mark one part as delivered, and the message with its last one.
    fn finish_part(&mut self, (at, index): (usize, usize)) {
        // the server is working through what we sent, so what we sent after this gets more time
        let deadline_ms = self.monotonic_ms.saturating_add(ANSWER_TIMEOUT_MS);
        for send in self.sending.outgoing.iter_mut().skip(at) {
            if let Some(due) = &mut send.deadline_ms {
                *due = deadline_ms;
            }
        }
        let Some(send) = self.sending.outgoing.get_mut(at) else {
            return;
        };
        if let Some(part) = send.parts.get_mut(index) {
            part.is_done = true;
        }
        if send.parts.iter().all(|part| part.is_done) {
            let id = self.sending.id_at((at, index));
            self.sending.outgoing.remove(at);
            self.events.extend(id.map(|id| Event::SendConfirmed { id }));
        }
    }

    fn fail_send(&mut self, at: usize, reason: SendFailure) {
        if let Some(send) = self.sending.outgoing.remove(at) {
            self.pacer.forget_send(send.serial, Some(&send.ping()));
            if let Some(id) = send.id.filter(|_| !send.is_over) {
                self.events.push_back(Event::SendFailed { id, reason });
            }
        }
    }

    /// Ask about every message the server has been silent about for too long, and give up on the
    /// ones we asked about. A late answer still finds them, up to the one to our `PING`.
    ///
    /// Silence alone says nothing: a server holds back a client that sends a lot, so the message
    /// may still be waiting its turn.
    pub(super) fn chase_sends(&mut self) {
        let now_ms = self.monotonic_ms;
        let is_overdue = |send: &Outgoing| send.deadline_ms.is_some_and(|due| due <= now_ms);
        let is_lost = |send: &Outgoing| is_overdue(send) && send.is_chased;
        while let Some(at) = self.sending.outgoing.iter().position(is_lost) {
            self.give_up(at, SendFailure::Unanswered);
            if let Some(send) = self.sending.outgoing.get_mut(at) {
                send.deadline_ms = None;
            }
        }
        let is_waiting = |send: &Outgoing| send.parts.iter().any(|part| !part.is_done);
        (self.sending.outgoing).retain(|send| !send.is_over || is_waiting(send));
        let mut pings = Vec::new();
        for send in &mut self.sending.outgoing {
            if is_overdue(send) {
                send.is_chased = true;
                send.deadline_ms = Some(now_ms.saturating_add(ANSWER_TIMEOUT_MS));
                pings.push(send.ping());
            }
        }
        for ping in pings {
            self.write_counted(&ping, false);
        }
    }

    /// End every message still waiting, because nothing will answer any of them now.
    pub(super) fn abandon_sends(&mut self) {
        while let Some(send) = self.sending.outgoing.front() {
            let reason = if send.parts.iter().any(|part| part.is_sent) {
                SendFailure::Unanswered
            } else {
                SendFailure::Disconnected
            };
            self.fail_send(0, reason);
        }
    }
}

#[cfg(feature = "e2ee")]
impl Client {
    /// Encrypt or refuse one line of a message. True when it left that way, and false when it may
    /// go as it is.
    fn release_private(
        &mut self,
        line: &RawMessage,
        ticket: Option<Ticket>,
    ) -> Result<bool, SendFailure> {
        let Some(Ticket::Part { serial, index }) = ticket else {
            return Ok(self.send_privately(line).is_some());
        };
        let is_it = |send: &Outgoing| send.serial == serial;
        let at = self.sending.outgoing.iter().position(is_it);
        let private = at
            .and_then(|at| self.sending.outgoing.get(at))
            .and_then(|send| send.private.as_ref());
        let is_private = private.is_some();
        let file = private.and_then(|private| private.file_of(index)).cloned();
        match self.gate(line, file.as_ref()) {
            Gate::Sealed(sealed) => {
                if let Some(send) = at.and_then(|at| self.sending.outgoing.get_mut(at)) {
                    let private = send.private.get_or_insert_default();
                    private.went_out(index, sealed);
                }
                Ok(true)
            }
            Gate::Withheld(withheld) => Err(SendFailure::Withheld {
                reason: withheld.reason,
            }),
            // the user ended encryption while this waited its turn
            Gate::Open if is_private => Err(SendFailure::Withheld {
                reason: crate::e2ee::WithheldReason::NotEncrypted,
            }),
            Gate::Open => Ok(false),
            Gate::Changed(_) => Ok(true),
        }
    }
}

#[cfg(feature = "e2ee")]
impl Sending {
    /// Say what is private about the newest message.
    pub(super) fn set_private(&mut self, private: Option<Private>) {
        if let Some(send) = self.outgoing.back_mut() {
            send.private = private;
        }
    }

    /// The part we encrypted into this tag value, as its text and what it was.
    pub(super) fn sealed_as(
        &self,
        target: &CaseFolded,
        value: &str,
    ) -> Option<(&str, crate::model::MessageEncryption)> {
        self.outgoing
            .iter()
            .filter(|send| send.target == *target)
            .find_map(|send| {
                let private = send.private.as_ref()?;
                let index = private.part_sent_as(value)?;
                let text = send.parts.get(index)?.echo.param(1)?;
                Some((text, private.encryption_of(index)))
            })
    }
}

const REPLY_TAGS: [&str; 1] = ["+draft/reply"];

/// The tags a message goes out with, or `None` when a server would not take them as they are.
fn client_tags(options: &SendOptions) -> Option<Vec<MessageTag>> {
    let is_client_tag = |name: &str| {
        name.len() > 1
            && name.starts_with('+')
            && checks::is_name(name)
            && !name.contains([';', '='])
    };
    if !options.tags.keys().all(|name| is_client_tag(name)) {
        return None;
    }
    let mut tags: Vec<MessageTag> = options
        .tags
        .iter()
        .map(|(name, value)| MessageTag::new(name.clone(), value.clone()))
        .collect();
    if let Some(msgid) = &options.reply_to {
        tags.push(MessageTag::new("+draft/reply", msgid.clone()));
    }
    if let Some(channel) = &options.context {
        tags.push(MessageTag::new("+draft/channel-context", channel.clone()));
    }
    let mut line = RawMessage::new("TAGMSG", [""]);
    let untagged = alloc::format!("{line}").len();
    for tag in &tags {
        line.tags.set(tag.clone());
    }
    let bytes = alloc::format!("{line}").len() - untagged;
    (bytes <= MAX_CLIENT_TAG_BYTES).then_some(tags)
}

/// The lines of one `draft/multiline` batch. Its tags go on the line that opens it.
fn batch_of(command: &str, target: &str, pieces: &[Piece], echo: &RawMessage) -> Vec<RawMessage> {
    // we never have two batches open at once, so one reference is enough
    const REFERENCE: &str = "m";
    let mut opening = RawMessage::new("BATCH", ["+m", "draft/multiline", target]);
    opening.tags = echo.tags.clone();
    let mut lines = alloc::vec![opening];
    for piece in pieces {
        let mut line = RawMessage::new(command, [target, piece.text.as_str()]);
        line.tags.set(MessageTag::new("batch", REFERENCE));
        if piece.continues {
            line.tags.set(MessageTag::flag(CONCAT_TAG));
        }
        lines.push(line);
    }
    lines.push(RawMessage::new("BATCH", ["-m"]));
    lines
}
