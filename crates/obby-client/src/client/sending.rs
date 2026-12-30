//! Sending a message and finding out how it ended.
//!
//! A message goes out as one or more parts, each a line or a `draft/multiline` batch, and each part
//! waits for the server to say what became of it. How it says so depends on what it supports: a
//! label on the echo or on an `ACK`, an unlabelled echo, or nothing at all, and then the answer to a
//! `PING` sent right behind the message tells us the server got that far without complaining.
//!
//! A server that answers each message and stays silent about one gets the same `PING` later. Only
//! when it answers that first do we know the message will never arrive.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Isupport, MAX_CLIENT_TAG_BYTES, MAX_LINE_BYTES, Message, Tag};

use super::compose::{BatchLimits, Piece, batches, cut, joined, lines_of};
use super::pacing::{Lane, Paced, Ticket};
use super::{Client, Event, checks};
use crate::command::{SendKind, SendOptions};
use crate::label::DEFAULT_TIMEOUT_MS;
use crate::model::MessageKey;

/// Why a message did not arrive, or a page of history did not come.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum SendFailure {
    /// The server said no.
    Refused {
        /// Its code, a numeric such as `404` or a word such as `MULTILINE_MAX_LINES`.
        code: String,
        /// Its explanation.
        text: String,
    },
    /// The server cannot do this.
    MissingCapability {
        /// The capability it would need.
        capability: String,
    },
    /// Part of what we were asked to send is something no server takes.
    Invalid {
        /// Which argument.
        argument: String,
    },
    /// The server went past it without saying what became of it.
    TimedOut,
    /// The connection is down, or went down before the server answered.
    Disconnected,
}

/// How long names may be when the server does not say: a username, and a host by RFC 1123.
const DEFAULT_USER_BYTES: usize = 11;
const DEFAULT_HOST_BYTES: usize = 63;

/// The least room for text we assume a line has.
const MIN_TEXT_BYTES: usize = 64;

const CONCAT_TAG: &str = "draft/multiline-concat";

const PING_PREFIX: &str = "obby-sent-";

/// The refusals that name the target of the message they answer, or nothing.
const REFUSALS: [&str; 20] = [
    "401", "402", "403", "404", "407", "411", "412", "413", "414", "415", "417", "477", "482",
    "486", "489", "492", "494", "499", "531", "716",
];

/// One line or one batch of a message.
#[derive(Debug)]
struct Part {
    /// The label its reply will carry, when the server labels replies.
    label: Option<String>,
    /// This part as everybody else gets it.
    echo: Message,
    is_batch: bool,
    is_sent: bool,
    is_done: bool,
}

/// A message on its way out.
#[derive(Debug)]
struct Outgoing {
    id: u64,
    serial: u64,
    target: CaseFolded,
    parts: Vec<Part>,
    /// The first part, once it has its place in the chat. It stands for the whole message.
    key: Option<MessageKey>,
    /// True when the server answers each part, and false when only a `PONG` can confirm them.
    is_answered: bool,
    /// When to ask whether the server is past this message, unless it answers before.
    deadline_ms: Option<u64>,
}

impl Outgoing {
    /// The `PING` behind this message. A server takes our lines in order, so once it answers this
    /// one it is done with every line before it.
    fn ping(&self) -> Message {
        Message::new("PING", [alloc::format!("{PING_PREFIX}{}", self.serial)])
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

    fn part(&self, matches: impl Fn(&Outgoing, &Part) -> bool) -> Option<(usize, usize)> {
        self.outgoing.iter().enumerate().find_map(|(at, send)| {
            let part = send
                .parts
                .iter()
                .position(|part| part.is_sent && !part.is_done && matches(send, part))?;
            Some((at, part))
        })
    }

    fn labelled(&self, label: &str) -> Option<(usize, usize)> {
        self.part(|_, part| part.label.as_deref() == Some(label))
    }

    /// The part an unlabelled echo answers: the one saying the same, or else the oldest to that
    /// target, because a server may strip formatting from what it relays.
    fn echoed(&self, message: &Message, isupport: &Isupport) -> Option<(usize, usize)> {
        let target = isupport.fold(message.param(0)?);
        let is_candidate = |send: &Outgoing, part: &Part| {
            send.target == target && part.label.is_none() && part.echo.is(&message.command)
        };
        self.part(|send, part| is_candidate(send, part) && part.echo.param(1) == message.param(1))
            .or_else(|| self.part(is_candidate))
    }

    /// The message a refusal is about.
    ///
    /// A server that labels its replies still leaves the label off some refusals, so we fall back
    /// to the target it names, and for a refusal that names none to the oldest message.
    fn refused(&self, message: &Message, isupport: &Isupport) -> Option<usize> {
        if let Some(label) = message.tag("label") {
            return self.labelled(label).map(|(at, _)| at);
        }
        let found = if message.is("FAIL") {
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
                        .any(|name| isupport.fold(name) == send.target)
            })
            .or_else(|| self.part(|_, part| is_ours(part)))
        } else if REFUSALS.contains(&message.command.as_str()) {
            let names_none = matches!(message.command.as_str(), "411" | "412" | "417");
            let named = message.param(1).map(|name| isupport.fold(name));
            self.part(|send, _| names_none || named.as_ref() == Some(&send.target))
        } else {
            None
        };
        found.map(|(at, _)| at)
    }
}

/// The code and the explanation of a line that says no.
pub(super) fn refusal(message: &Message) -> Option<(String, String)> {
    let text = message.trailing().unwrap_or_default().to_string();
    if message.is("FAIL") {
        return Some((message.param(1)?.to_string(), text));
    }
    let is_error = message.command.len() == 3
        && (message.command.starts_with(['4', '5']) || message.is("716"))
        && message.command.bytes().all(|b| b.is_ascii_digit());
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
            Ok(parts) => self.queue_parts(id, target, parts),
            Err(reason) => self.events.push_back(Event::SendFailed { id, reason }),
        }
    }

    /// Cut a message into the lines of each part, with what each part looks like to everybody else.
    fn compose(
        &self,
        target: &str,
        text: &str,
        options: &SendOptions,
    ) -> Result<Vec<(Vec<Message>, Message)>, SendFailure> {
        let invalid = |argument: &str| SendFailure::Invalid {
            argument: argument.to_string(),
        };
        if self.phase != super::Phase::Registered {
            return Err(SendFailure::Disconnected);
        }
        if text.contains('\0') {
            return Err(invalid("text"));
        }
        let lines = lines_of(text);
        if lines.is_empty() {
            return Err(invalid("text"));
        }
        let tags = client_tags(options).ok_or_else(|| invalid("tags"))?;
        if !tags.is_empty() && !self.caps.has("message-tags") {
            return Err(SendFailure::MissingCapability {
                capability: "message-tags".to_string(),
            });
        }

        let (command, open, close) = match options.kind {
            SendKind::Message => ("PRIVMSG", "", ""),
            SendKind::Notice => ("NOTICE", "", ""),
            SendKind::Action => ("PRIVMSG", "\u{1}ACTION ", "\u{1}"),
        };
        let room = self.text_bytes(command, target) - open.len() - close.len();
        // a server refuses a CTCP in a batch, and relays a whisper line by line
        let can_batch = options.kind != SendKind::Action && options.context.is_none();
        let limits = self
            .caps
            .value("draft/multiline")
            .filter(|_| can_batch && self.caps.has("batch"))
            .and_then(BatchLimits::parse);

        let pieces: Vec<Vec<Piece>> = match limits {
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
            let mut echo = Message::new(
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
        let me = self.model.person(&self.isupport.fold(&self.nick));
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
        let around = [self.nick.len(), user, host, command.len(), target.len()]
            .into_iter()
            .fold(punctuation, usize::saturating_add);
        line.max(MAX_LINE_BYTES)
            .saturating_sub(around)
            .max(MIN_TEXT_BYTES)
    }

    fn queue_parts(&mut self, id: u64, target: &str, parts: Vec<(Vec<Message>, Message)>) {
        let serial = self.sending.next_serial;
        self.sending.next_serial += 1;
        let has_labels = self.caps.has("labeled-response");
        let mut waiting = Vec::with_capacity(parts.len());
        for (index, (mut lines, mut echo)) in parts.into_iter().enumerate() {
            let label = has_labels.then(|| self.labels.generate());
            if let (Some(label), Some(first)) = (&label, lines.first_mut()) {
                first.tags.set(Tag::new("label", label.clone()));
            }
            let is_batch = lines.len() > 1;
            self.pacer.queue(
                Lane::Send,
                Paced {
                    lines,
                    ticket: Some(Ticket::Part { serial, index }),
                },
            );
            echo.source = Some(self.our_source());
            waiting.push(Part {
                label,
                echo,
                is_batch,
                is_sent: false,
                is_done: false,
            });
        }
        let send = Outgoing {
            id,
            serial,
            target: self.isupport.fold(target),
            parts: waiting,
            key: None,
            is_answered: has_labels || self.caps.has("echo-message"),
            deadline_ms: None,
        };
        if !send.is_answered {
            self.pacer.queue(Lane::Send, send.ping().into());
        }
        self.sending.outgoing.push_back(send);
        self.release_paced();
    }

    pub(super) fn our_source(&self) -> obby_proto::Source {
        obby_proto::Source {
            name: self.nick.clone(),
            user: None,
            host: None,
        }
    }

    /// Send as much of what is waiting as the server has room for.
    pub(super) fn release_paced(&mut self) {
        while let Some(paced) = self.pacer.pop_due(self.monotonic_ms) {
            let is_out = paced.lines.iter().all(|line| self.send_line(line));
            let deadline_ms = self.monotonic_ms.saturating_add(DEFAULT_TIMEOUT_MS);
            match paced.ticket {
                Some(Ticket::Part { serial, index }) => {
                    self.part_went_out(serial, index, is_out, deadline_ms);
                }
                Some(Ticket::History { serial }) => self.history.went_out(serial, deadline_ms),
                None => {}
            }
        }
    }

    fn part_went_out(&mut self, serial: u64, index: usize, is_out: bool, deadline_ms: u64) {
        let is_it = |send: &Outgoing| send.serial == serial;
        let Some(at) = self.sending.outgoing.iter().position(is_it) else {
            return;
        };
        if !is_out {
            let argument = "text".to_string();
            self.fail_send(at, SendFailure::Invalid { argument });
            return;
        }
        if let Some(send) = self.sending.outgoing.get_mut(at) {
            send.deadline_ms = send.is_answered.then_some(deadline_ms);
            if let Some(part) = send.parts.get_mut(index) {
                part.is_sent = true;
            }
        }
    }

    /// Fail the message this line refuses. True when there was one, and then the host hears about
    /// it as the end of that message.
    pub(super) fn settle_refused(&mut self, message: &Message) -> bool {
        let Some((code, text)) = refusal(message) else {
            return false;
        };
        let Some(at) = self.sending.refused(message, &self.isupport) else {
            return false;
        };
        self.fail_send(at, SendFailure::Refused { code, text });
        true
    }

    /// Settle the part this line answers, once the line itself is in the model.
    pub(super) fn settle_answered(&mut self, message: &Message, key: Option<MessageKey>) {
        let is_echo = (message.is("PRIVMSG") || message.is("NOTICE"))
            && message
                .source
                .as_ref()
                .is_some_and(|source| self.isupport.fold(&source.name) == self.our_key());
        let found = match message.tag("label") {
            // a reply of several lines settles when its batch closes, unless this is the echo
            Some(label) if is_echo || !message.tags.contains("batch") => {
                self.sending.labelled(label)
            }
            None if is_echo => self.sending.echoed(message, &self.isupport),
            _ => None,
        };
        if let Some(found) = found {
            self.finish_part(found, key.filter(|_| is_echo));
        }
    }

    /// The reply to a labelled command is complete, and it held no refusal.
    pub(super) fn settle_label(&mut self, label: &str) {
        if let Some(found) = self.sending.labelled(label) {
            self.finish_part(found, None);
        }
    }

    /// The server answered the `PING` behind a message, so it is done with everything before it.
    pub(super) fn settle_pong(&mut self, token: &str) {
        let serial = token.strip_prefix(PING_PREFIX).map(str::parse::<u64>);
        let Some(Ok(serial)) = serial else { return };
        // a deadline still running means another part went out behind this `PING`
        let lost = self.sending.part(|send, _| {
            send.serial == serial && send.is_answered && send.deadline_ms.is_none()
        });
        if let Some((at, _)) = lost {
            self.fail_send(at, SendFailure::TimedOut);
        }
        while let Some(found) = self
            .sending
            .part(|send, _| send.serial == serial && !send.is_answered)
        {
            self.finish_part(found, None);
        }
    }

    pub(super) fn our_key(&self) -> CaseFolded {
        self.isupport.fold(&self.nick)
    }

    /// Mark one part as delivered, recording it ourselves when no echo did.
    fn finish_part(&mut self, (at, index): (usize, usize), key: Option<MessageKey>) {
        let part = self
            .sending
            .outgoing
            .get_mut(at)
            .and_then(|send| send.parts.get_mut(index));
        let Some(part) = part else { return };
        part.is_done = true;
        let echo = part.echo.clone();
        let key = key
            .or_else(|| self.fold(&echo))
            .unwrap_or_else(|| self.model.next_message_key(self.latest_ms));
        let Some(send) = self.sending.outgoing.get_mut(at) else {
            return;
        };
        let key = *send.key.get_or_insert(key);
        if send.parts.iter().all(|part| part.is_done) {
            let id = send.id;
            self.sending.outgoing.remove(at);
            self.events.push_back(Event::SendConfirmed { id, key });
        }
    }

    fn fail_send(&mut self, at: usize, reason: SendFailure) {
        if let Some(send) = self.sending.outgoing.remove(at) {
            self.pacer.forget_send(send.serial);
            self.events.push_back(Event::SendFailed {
                id: send.id,
                reason,
            });
        }
    }

    /// Ask about every message the server has been silent about for too long.
    ///
    /// Silence alone says nothing: a server holds back a client that sends a lot, so the message
    /// may still be waiting its turn.
    pub(super) fn chase_sends(&mut self) {
        let now_ms = self.monotonic_ms;
        let overdue: Vec<Message> = self
            .sending
            .outgoing
            .iter_mut()
            .filter_map(|send| {
                send.deadline_ms.take_if(|due| *due <= now_ms)?;
                Some(send.ping())
            })
            .collect();
        for ping in overdue {
            self.send_line(&ping);
        }
    }

    /// End every message still waiting, because nothing will answer any of them now.
    pub(super) fn abandon_sends(&mut self) {
        while !self.sending.outgoing.is_empty() {
            self.fail_send(0, SendFailure::Disconnected);
        }
    }
}

const REPLY_TAGS: [&str; 1] = ["+draft/reply"];

/// The tags a message goes out with, or `None` when a server would not take them as they are.
fn client_tags(options: &SendOptions) -> Option<Vec<Tag>> {
    let is_client_tag = |name: &str| {
        name.len() > 1
            && name.starts_with('+')
            && checks::is_name(name)
            && !name.contains([';', '='])
    };
    if !options.tags.keys().all(|name| is_client_tag(name)) {
        return None;
    }
    let mut tags: Vec<Tag> = options
        .tags
        .iter()
        .map(|(name, value)| Tag::new(name.clone(), value.clone()))
        .collect();
    if let Some(msgid) = &options.reply_to {
        tags.push(Tag::new("+draft/reply", msgid.clone()));
    }
    if let Some(channel) = &options.context {
        tags.push(Tag::new("+draft/channel-context", channel.clone()));
    }
    let mut line = Message::new("TAGMSG", [""]);
    let untagged = alloc::format!("{line}").len();
    for tag in &tags {
        line.tags.set(tag.clone());
    }
    let bytes = alloc::format!("{line}").len() - untagged;
    (bytes <= MAX_CLIENT_TAG_BYTES).then_some(tags)
}

/// The lines of one `draft/multiline` batch. Its tags go on the line that opens it.
fn batch_of(command: &str, target: &str, pieces: &[Piece], echo: &Message) -> Vec<Message> {
    // we never have two batches open at once, so one reference is enough
    const REFERENCE: &str = "m";
    let mut opening = Message::new("BATCH", ["+m", "draft/multiline", target]);
    opening.tags = echo.tags.clone();
    let mut lines = alloc::vec![opening];
    for piece in pieces {
        let mut line = Message::new(command, [target, piece.text.as_str()]);
        line.tags.set(Tag::new("batch", REFERENCE));
        if piece.continues {
            line.tags.set(Tag::flag(CONCAT_TAG));
        }
        lines.push(line);
    }
    lines.push(Message::new("BATCH", ["-m"]));
    lines
}
