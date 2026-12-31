//! What lands in a chat: messages, the rows that say who came and went, and what happens to a
//! message after it was sent.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Casemapping, RawMessage as Line};

use super::{Context, MessageEdit, ModelChange, read_marker_moved};
use crate::batch::{NETJOIN, NETSPLIT, NETWORK_BATCH_TAG};
#[cfg(feature = "obby")]
use crate::extensions::{BotInvocation, INVOKED_BY_TAG};
use crate::model::{Chat as ChatMut, ChatMessage, MAX_EMOJI_BYTES, MessageKind, is_server};

/// How many tags one message keeps, and how many bytes they may hold together.
const MAX_KEPT_TAGS: usize = 32;
const MAX_KEPT_TAG_BYTES: usize = 8 * 1024;

/// Tags a [`ChatMessage`] already carries as a field, or that only mean something on the wire.
const MODELLED_TAGS: &[&str] = &[
    "msgid",
    "time",
    "account",
    "batch",
    "label",
    "+reply",
    "+draft/reply",
    "+channel-context",
    "+draft/channel-context",
    "draft/multiline-concat",
    NETWORK_BATCH_TAG,
    #[cfg(feature = "obby")]
    INVOKED_BY_TAG,
];

/// Something a page of history says happened to a message that is not in the page.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct HistoryEdit {
    /// The message it happened to.
    pub msgid: String,
    /// What happened.
    pub edit: MessageEdit,
}

/// A page of one chat's history while we read it.
pub(crate) struct Page {
    target: String,
    key: CaseFolded,
    pub(crate) messages: Vec<ChatMessage>,
    pub(crate) edits: Vec<HistoryEdit>,
}

impl Page {
    pub(crate) fn new(target: &str, key: CaseFolded) -> Self {
        Self {
            target: target.to_string(),
            key,
            messages: Vec::new(),
            edits: Vec::new(),
        }
    }

    fn get(&self, msgid: &str) -> Option<&ChatMessage> {
        let is_it = |message: &&ChatMessage| message.msgid.as_deref() == Some(msgid);
        self.messages.iter().find(is_it)
    }

    /// Put an edit on its message, or beside the page when the message is not in it.
    fn edit(&mut self, msgid: String, edit: MessageEdit, casemapping: Casemapping) {
        let is_it = |message: &&mut ChatMessage| message.msgid.as_ref() == Some(&msgid);
        if let Some(message) = self.messages.iter_mut().find(is_it) {
            message.apply(&edit, casemapping);
        } else {
            self.edits.push(HistoryEdit { msgid, edit });
        }
    }
}

/// The chat a line belongs to.
pub(crate) struct Chat {
    pub(crate) key: CaseFolded,
    /// Its name, as the model spells it when the model holds it.
    pub(crate) name: String,
    pub(crate) is_channel: bool,
    /// True when this is a private message sent in a channel rather than in a conversation.
    is_whisper: bool,
}

/// The tag that names the message this line is about.
///
/// The server sends `+reply` from one module and `+draft/reply` from another, so we read both.
fn reply_tag(line: &Line) -> Option<&str> {
    line.tag("+reply").or_else(|| line.tag("+draft/reply"))
}

fn context_tag(line: &Line) -> Option<&str> {
    line.tag("+channel-context")
        .or_else(|| line.tag("+draft/channel-context"))
}

/// Find the chat a line belongs to.
///
/// Every handler asks this one function, so a message, a reaction to it and its deletion always
/// land in the same place.
pub(crate) fn chat_of(ctx: &Context<'_>, line: &Line) -> Option<Chat> {
    // a message to `@#channel` is addressed to the operators of that channel and still belongs in it
    let target = line
        .param(0)
        .unwrap_or_default()
        .trim_start_matches(|c| ctx.isupport.is_statusmsg(c));
    let is_channel = ctx.isupport.is_channel(target);
    let sender = Context::sender(line);
    if !is_channel && let Some(channel) = whispered_in(ctx, line, &sender) {
        return Some(Chat {
            is_whisper: true,
            ..named(ctx, channel)
        });
    }
    if let Some(page) = &ctx.history {
        return Some(named(ctx, &page.target));
    }
    if is_channel || target.is_empty() {
        return is_channel.then(|| named(ctx, target));
    }
    let partner = if ctx.is_me(&sender) { target } else { &sender };
    (!partner.is_empty()).then(|| named(ctx, partner))
}

pub(super) fn named(ctx: &Context<'_>, name: &str) -> Chat {
    let key = ctx.fold(name);
    let held = ctx
        .model
        .channel(&key)
        .map(|channel| &channel.name)
        .or_else(|| ctx.model.conversation(&key).map(|query| &query.nick));
    Chat {
        name: held.map_or_else(|| name.to_string(), Clone::clone),
        is_channel: ctx.isupport.is_channel(name),
        key,
        is_whisper: false,
    }
}

/// The channel a private message says it was sent in.
///
/// Anyone can write the tag, so we believe it only for a channel we share with the sender.
fn whispered_in<'a>(ctx: &Context<'_>, line: &'a Line, sender: &str) -> Option<&'a str> {
    let channel = context_tag(line).filter(|name| ctx.isupport.is_channel(name))?;
    let held = ctx.model.channel(&ctx.fold(channel))?;
    (ctx.is_me(sender) || held.members.contains_key(&ctx.fold(sender))).then_some(channel)
}

/// Fold a `PRIVMSG` or `NOTICE` into the chat it belongs to.
pub(super) fn message(
    ctx: &mut Context<'_>,
    line: &Line,
    command: &str,
) -> Option<Vec<ModelChange>> {
    let chat = chat_of(ctx, line)?;
    // what a server tells us alone is no conversation
    if !chat.is_channel && is_server(&Context::sender(line)) {
        return None;
    }
    let body = line.param(1).unwrap_or_default().to_string();
    let (kind, text) = if command == "NOTICE" {
        (MessageKind::Notice, body)
    } else {
        match obby_proto::parse_ctcp(&body) {
            Some(ctcp) => (
                MessageKind::Ctcp {
                    command: ctcp.command.to_ascii_uppercase(),
                },
                ctcp.params,
            ),
            None => (MessageKind::Privmsg, body),
        }
    };

    let mut message = described(ctx, line, kind);
    message.text = text;
    message.reply_to = reply_tag(line).map(ToString::to_string);
    #[cfg(feature = "obby")]
    {
        message.invoked_by = line.tag(INVOKED_BY_TAG).and_then(BotInvocation::decode);
        if let Some(invoked) = &mut message.invoked_by {
            let bot = ctx.fold(&message.sender);
            ctx.bots.hide_passwords(bot.as_str(), invoked);
        }
    }
    if chat.is_whisper {
        message.context = context_tag(line).map(ToString::to_string);
    }
    message.recipient = line
        .param(0)
        .filter(|to| chat.is_whisper || to.starts_with(|c| ctx.isupport.is_statusmsg(c)))
        .map(ToString::to_string);
    #[cfg(feature = "e2ee")]
    {
        message.encryption = ctx.encryption.take();
    }
    message.mentions_me = !message.own && addresses_us(ctx, &chat, &message);
    insert(ctx, &chat, message)
}

/// The row an event leaves in a chat's timeline, such as somebody joining.
fn row_of(line: &Line, command: &str) -> Option<(MessageKind, String)> {
    let param = |index| line.param(index).unwrap_or_default().to_string();
    Some(match command {
        "JOIN" => {
            let netjoin = line.tag(NETWORK_BATCH_TAG) == Some(NETJOIN);
            (MessageKind::Join { netjoin }, String::new())
        }
        "PART" => (MessageKind::Part, param(1)),
        "QUIT" => {
            let netsplit = line.tag(NETWORK_BATCH_TAG) == Some(NETSPLIT);
            (MessageKind::Quit { netsplit }, param(0))
        }
        "KICK" => (MessageKind::Kick { target: param(1) }, param(2)),
        "NICK" => (MessageKind::Nick { new_nick: param(0) }, String::new()),
        "TOPIC" => (MessageKind::Topic, param(1)),
        "MODE" | "PROP" => (MessageKind::Mode, line.params.get(1..)?.join(" ")),
        _ => return None,
    })
}

/// Add the row for an event to a chat.
fn row(ctx: &mut Context<'_>, chat: &Chat, line: &Line, command: &str) -> Option<Vec<ModelChange>> {
    let (kind, text) = row_of(line, command)?;
    let mut message = described(ctx, line, kind);
    message.text = text;
    insert(ctx, chat, message)
}

/// Add the row for an event to a channel we are in.
pub(super) fn channel_row(
    ctx: &mut Context<'_>,
    channel: &CaseFolded,
    line: &Line,
) -> Vec<ModelChange> {
    let Some(name) = ctx.model.channel(channel).map(|held| held.name.clone()) else {
        return Vec::new();
    };
    let chat = named(ctx, &name);
    row(ctx, &chat, line, &line.command.to_ascii_uppercase()).unwrap_or_default()
}

/// Fold one line of replayed history.
///
/// It says what happened back then and nothing about who is here now, so it only ever adds a row
/// or changes a message.
pub(super) fn replayed(
    ctx: &mut Context<'_>,
    line: &Line,
    command: &str,
) -> Option<Vec<ModelChange>> {
    match command {
        "PRIVMSG" | "NOTICE" => message(ctx, line, command),
        "TAGMSG" => tagged(ctx, line),
        "REDACT" => redact(ctx, line),
        _ => {
            let chat = chat_of(ctx, line)?;
            row(ctx, &chat, line, command)
        }
    }
}

/// A message with everything its line says about who sent it and when.
fn described(ctx: &mut Context<'_>, line: &Line, kind: MessageKind) -> ChatMessage {
    let time_ms = ctx.stamp(line);
    let key = ctx.model.next_message_key(time_ms);
    let mut message = ChatMessage::new(key, Context::sender(line), kind);
    message.msgid = line.tag("msgid").map(ToString::to_string);
    message.account = line.tag("account").map(ToString::to_string);
    let source = line.source.as_ref();
    message.username = source.and_then(|source| source.user.clone());
    message.host = source.and_then(|source| source.host.clone());
    message.tags = kept_tags(line, MODELLED_TAGS);
    message.historical = ctx.history.is_some();
    message.own = is_ours(ctx, line);
    message
}

/// True when we sent this line.
///
/// Our nick may have belonged to somebody else back then, so in history an account decides whenever
/// both sides have one.
pub(crate) fn is_ours(ctx: &Context<'_>, line: &Line) -> bool {
    if ctx.history.is_some()
        && let (Some(theirs), Some(ours)) = (line.tag("account"), ctx.model.me.account.as_deref())
    {
        return ctx.casemapping().eq(theirs, ours);
    }
    ctx.is_me(&Context::sender(line))
}

/// The tags of a line, without the named ones, up to a count and a size.
pub(crate) fn kept_tags(line: &Line, without: &[&str]) -> BTreeMap<String, String> {
    let mut kept = BTreeMap::new();
    let mut bytes = 0;
    let wanted = line
        .tags
        .iter()
        .filter(|tag| !without.contains(&tag.key.as_str()))
        .take(MAX_KEPT_TAGS);
    for tag in wanted {
        let value = tag.value.clone().unwrap_or_default();
        bytes += tag.key.len() + value.len();
        if bytes > MAX_KEPT_TAG_BYTES {
            break;
        }
        kept.insert(tag.key.clone(), value);
    }
    kept
}

/// True when a message names us or answers something we said.
fn addresses_us(ctx: &Context<'_>, chat: &Chat, message: &ChatMessage) -> bool {
    mentions(ctx.casemapping(), &message.text, &ctx.model.me.nick)
        || message
            .reply_to
            .as_deref()
            .and_then(|msgid| {
                let paged = ctx.history.as_ref().and_then(|page| page.get(msgid));
                paged.or_else(|| ctx.model.log(&chat.key)?.get(msgid))
            })
            .is_some_and(|answered| answered.own)
}

/// The page being read, when it is of this chat. The page of a conversation also holds the whispers
/// between the two of us, and each of those belongs to its channel.
fn page_of<'a>(history: &'a mut Option<&mut Page>, chat: &Chat) -> Option<&'a mut Page> {
    history.as_deref_mut().filter(|page| page.key == chat.key)
}

/// Put a message in its chat, counting it when we have not read it, or in the page it came with.
///
/// `None` for a channel we are not in, so a server cannot name channels into being.
fn insert(ctx: &mut Context<'_>, chat: &Chat, message: ChatMessage) -> Option<Vec<ModelChange>> {
    if let Some(page) = page_of(&mut ctx.history, chat) {
        // the host files a message by its key, so one we already hold keeps the key it has
        let log = ctx.model.log_mut(&chat.key);
        let held = log.and_then(|log| log.recognise(&message));
        page.messages.push(ChatMessage {
            historical: true,
            ..held.cloned().unwrap_or(message)
        });
        return Some(Vec::new());
    }
    let mut held: ChatMut<'_> = if chat.is_channel {
        ctx.model.channel_mut(&chat.key)?.into()
    } else {
        ctx.model
            .conversation_or_insert(chat.key.clone(), &chat.name)
            .into()
    };
    if !held.insert(message.clone()) {
        return Some(Vec::new());
    }
    let (_, unread, mentions) = held.unread();
    Some(alloc::vec![ModelChange::MessageAdded {
        target: chat.name.clone(),
        message: Box::new(message),
        send_id: None,
        unread,
        mentions,
    }])
}

/// Fold a `TAGMSG`, which carries no text and is about another message.
///
/// `None` when it is none of the kinds we know.
pub(super) fn tagged(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    if let Some(changes) = reaction(ctx, line) {
        return Some(changes);
    }
    #[cfg(feature = "obby")]
    if let Some((msgid, preview)) = crate::extensions::LinkPreview::parse(line) {
        // the server has to fetch the page first, so this arrives long after the message did
        return edit_message(ctx, line, msgid, MessageEdit::Preview { preview });
    }
    None
}

fn reaction(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let (emoji, adding) = match (line.tag("+draft/react"), line.tag("+draft/unreact")) {
        (Some(emoji), _) => (emoji.to_string(), true),
        (None, Some(emoji)) => (emoji.to_string(), false),
        (None, None) => return None,
    };
    let msgid = reply_tag(line)?.to_string();
    if emoji.len() > MAX_EMOJI_BYTES {
        return Some(Vec::new());
    }
    let by = Context::sender(line);
    let edit = if adding {
        MessageEdit::React { by, emoji }
    } else {
        MessageEdit::Unreact { by, emoji }
    };
    edit_message(ctx, line, msgid, edit)
}

/// Mark a message deleted, keeping what it said.
///
/// Throwing the content away leaves no way to show who deleted what, and a client that has already
/// shown the message to someone gains nothing by forgetting it.
pub(super) fn redact(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let msgid = line.param(1)?.to_string();
    let edit = MessageEdit::Redact {
        by: Context::sender(line),
        reason: line.param(2).map(ToString::to_string),
    };
    edit_message(ctx, line, msgid, edit)
}

/// Record what happened to a message on our copy, when we hold one, and tell the host.
///
/// The host hears about a message we no longer hold too, because its own store may.
fn edit_message(
    ctx: &mut Context<'_>,
    line: &Line,
    msgid: String,
    edit: MessageEdit,
) -> Option<Vec<ModelChange>> {
    // people react to what they can see, which is in the chat they react in
    let is_reaction = matches!(
        edit,
        MessageEdit::React { .. } | MessageEdit::Unreact { .. }
    );
    let chat = if is_reaction {
        chat_of(ctx, line)?
    } else {
        edited_chat(ctx, line, &msgid)?
    };
    let casemapping = ctx.casemapping();
    let is_new = ctx
        .model
        .log_mut(&chat.key)
        .and_then(|log| log.get_mut(&msgid))
        .is_none_or(|message| message.apply(&edit, casemapping));
    if let Some(page) = page_of(&mut ctx.history, &chat) {
        page.edit(msgid, edit, casemapping);
        return Some(Vec::new());
    }
    if !is_new {
        return Some(Vec::new());
    }
    let is_deleted = matches!(edit, MessageEdit::Redact { .. });
    let mut changes = alloc::vec![ModelChange::MessageEdited {
        target: chat.name.clone(),
        msgid,
        edit
    }];
    if is_deleted
        && let Some(mut held) = ctx.model.chat_mut(&chat.key)
        && held.recount()
    {
        changes.push(read_marker_moved(chat.name, &held));
    }
    Some(changes)
}

/// The chat holding the message an edit is about.
///
/// The server or an operator can act on a private message, and then the sender of the line is
/// neither side of the conversation, so we look for who holds the message.
fn edited_chat(ctx: &Context<'_>, line: &Line, msgid: &str) -> Option<Chat> {
    let chat = chat_of(ctx, line)?;
    let is_held = |key| ctx.model.log(key).is_some_and(|log| log.contains(msgid));
    if chat.is_channel || is_held(&chat.key) {
        return Some(chat);
    }
    let holder = ctx
        .model
        .conversations()
        .find(|(key, _)| is_held(key))
        .map(|(_, query)| named(ctx, &query.nick));
    Some(holder.unwrap_or(chat))
}

/// True when this character may appear in a nick.
///
/// Letters and digits, plus the punctuation RFC 1459 allows. It decides where a nick ends, so that
/// `bob` does not match inside `bobby`.
fn is_nick_char(c: char) -> bool {
    c.is_alphanumeric() || "[]\\`_^{|}-".contains(c)
}

/// True when this text addresses `nick`, under the server's casemapping.
///
/// The fold is the whole point. A server folding the bracket alphabet treats `[nick]` and `{NICK}`
/// as one person, and an ASCII lowercase misses that, which is why highlights are unreliable in the
/// reference client.
pub(super) fn mentions(casemapping: Casemapping, text: &str, nick: &str) -> bool {
    if nick.is_empty() {
        return false;
    }
    let folded_nick = casemapping.fold(nick);
    let needle = folded_nick.as_str();
    let folded: String = text.chars().map(|c| casemapping.fold_char(c)).collect();

    let mut from = 0;
    while let Some(offset) = folded.get(from..).and_then(|rest| rest.find(needle)) {
        let start = from + offset;
        let end = start + needle.len();
        let before = folded.get(..start).and_then(|s| s.chars().next_back());
        let after = folded.get(end..).and_then(|s| s.chars().next());
        if !before.is_some_and(is_nick_char) && !after.is_some_and(is_nick_char) {
            return true;
        }
        from = end;
    }
    false
}
