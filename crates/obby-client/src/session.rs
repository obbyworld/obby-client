//! Turning protocol lines into model changes.
//!
//! Kept apart from the connection state machine in `client.rs`, which is only concerned with getting
//! registered and staying connected. Everything here assumes registration already happened.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Casemapping, Isupport, RawMessage as Line, parse_channel_modes};

use crate::model::{
    Channel, Chat, ChatMessage, MAX_CHANNELS, MAX_MODES, Member, MessageKey, Model, Person,
    ReadMarker, Whois, insert_within, set_metadata,
};
use crate::wall_clock::WallClock;

mod messages;
pub(crate) mod whois;

pub use messages::HistoryEdit;
#[cfg(feature = "obby")]
pub(crate) use messages::is_ours;
pub(crate) use messages::{Page, chat_of, kept_tags};

/// Something that happened to a message after it was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum MessageEdit {
    /// Someone reacted to it.
    React {
        /// Who, as they spell their nick.
        by: String,
        /// The emoji.
        emoji: String,
        /// Their username, when the server says.
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        username: Option<String>,
        /// Their host, when the server says.
        #[cfg_attr(feature = "ts", ts(optional = nullable))]
        host: Option<String>,
    },
    /// Someone took their reaction back.
    Unreact {
        /// Who, as they spell their nick.
        by: String,
        /// The emoji.
        emoji: String,
    },
    /// Someone deleted it.
    Redact {
        /// Who, as they spell their nick.
        by: String,
        /// Why, when they said.
        reason: Option<String>,
    },
    /// The server built a preview of the first link in it.
    #[cfg(feature = "obby")]
    Preview {
        /// The preview.
        preview: crate::extensions::LinkPreview,
    },
}

/// What changed, for a host that wants to react without diffing the whole model.
///
/// Every change carries the new value, so a host applies it to its own copy without reading the
/// model back.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum ModelChange {
    /// A message landed in a channel or a conversation.
    ///
    /// The engine keeps the newest messages of a chat only, so it says this again when a server
    /// repeats one it no longer keeps. A host with its own store knows it by its `msgid`.
    MessageAdded {
        /// The channel or nick it belongs to, as the server spells it.
        target: String,
        /// The message.
        message: Box<ChatMessage>,
        /// The host's id for the [`Command::Send`](crate::Command::Send) this came from, when it is
        /// ours and we sent it on this connection.
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        send_id: Option<u64>,
        /// How many messages there are unread now.
        unread: u32,
        /// How many of those mention us.
        mentions: u32,
    },
    /// The message at `key` is another row now: the server's own copy of one that
    /// [`Command::ReadPushed`](crate::Command::ReadPushed) brought. Put it in the place of that row, or
    /// add it when you have none, and announce nothing, since it was announced before.
    ///
    /// It can have more text and another time, and so another `key`. A page of history can hold it
    /// too, right after this.
    MessageReplaced {
        /// The channel or nick it belongs to, as the server spells it.
        target: String,
        /// The key of the row to replace.
        key: MessageKey,
        /// The message.
        message: Box<ChatMessage>,
        /// How many messages there are unread now.
        unread: u32,
        /// How many of those mention us.
        mentions: u32,
    },
    /// A message gained or lost a reaction, was deleted, or got its link preview.
    ///
    /// We send this for messages the model does not hold too, because the host may keep them.
    MessageEdited {
        /// Where the message is.
        target: String,
        /// The message it happened to.
        msgid: String,
        /// What happened.
        edit: MessageEdit,
    },
    /// We joined a channel, or are back in it after a reconnect.
    ChannelJoined {
        /// The channel.
        channel: String,
        /// When, in milliseconds since the Unix epoch, when the server said.
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        at_ms: Option<u64>,
    },
    /// We are not in a channel, or no longer.
    ChannelParted {
        /// The channel.
        channel: String,
        /// Why.
        why: Parted,
    },
    /// Someone joined a channel we are in, or something we know about them changed.
    MemberChanged {
        /// The channel.
        channel: String,
        /// Who they are and what they hold there.
        member: Box<Member>,
    },
    /// Someone is no longer in a channel we are in.
    MemberLeft {
        /// The channel.
        channel: String,
        /// Who left.
        nick: String,
    },
    /// The server finished listing who is in a channel. Read the whole list again.
    MembersReset {
        /// The channel.
        channel: String,
    },
    /// Something we know about ourselves or a person we have a private conversation with changed.
    PersonChanged {
        /// Who they are now.
        person: Box<Person>,
    },
    /// A channel's topic changed.
    ChannelTopicChanged {
        /// The channel.
        channel: String,
        /// The topic now, or nothing when it was cleared.
        topic: Option<String>,
        /// Who set it, when the server said.
        by: Option<String>,
        /// When, in milliseconds since the Unix epoch, when the server said.
        #[cfg_attr(feature = "ts", ts(type = "number | null"))]
        at_ms: Option<u64>,
    },
    /// Someone changed nick, possibly us. When we hold a conversation under both nicks, they are
    /// one from now on.
    NickChanged {
        /// What they were called.
        from: String,
        /// What they are called now.
        to: String,
    },
    /// A channel's modes changed.
    ChannelModesChanged {
        /// The channel.
        channel: String,
        /// Every mode it has now, by letter, with its argument.
        modes: BTreeMap<char, Option<String>>,
        /// Every mode it has now, by name, with its argument.
        named_modes: BTreeMap<String, Option<String>>,
    },
    /// We hold a private conversation no longer, as
    /// [`Command::ForgetConversation`](crate::Command::ForgetConversation) asked.
    ConversationForgotten {
        /// Who it was with.
        nick: String,
    },
    /// Our own user modes changed.
    OurModesChanged {
        /// The letter of every mode we have now.
        modes: String,
    },
    /// How far we have read a chat changed, and the counts with it.
    ReadMarkerMoved {
        /// The channel or person.
        target: String,
        /// How far we have read now.
        read_marker: ReadMarker,
        /// Messages after the marker.
        unread: u32,
        /// How many of those mention us.
        mentions: u32,
    },
    /// A metadata key changed on a person, a channel, or us.
    MetadataChanged {
        /// Whose metadata changed.
        target: String,
        /// The key that changed.
        key: String,
        /// Its value now, or nothing when it was cleared.
        value: Option<String>,
    },
    /// A `WHOIS` reply finished.
    WhoisReceived {
        /// Who it describes.
        nick: String,
        /// Everything the server said about them, or nothing when nobody has this nick.
        whois: Option<Box<Whois>>,
    },
    /// A channel changed its name and is the same channel, with the same people and messages.
    ChannelRenamed {
        /// What it was called.
        from: String,
        /// What it is called now.
        to: String,
    },
}

/// Why we are not in a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum Parted {
    /// We left it.
    Left,
    /// Someone removed us from it.
    Kicked {
        /// Who.
        by: String,
        /// Why, when they said.
        reason: Option<String>,
    },
    /// The server did not let us in.
    ///
    /// We keep a channel we already held, with its messages, and join it again on the next
    /// connection. Leave it with [`Command::Part`](crate::Command::Part).
    Refused {
        /// The numeric or the code the server answered with, such as `475` for a missing key.
        code: String,
        /// What it says to a person.
        text: String,
        /// The channel the server puts us in for it. Its [`ModelChange::ChannelJoined`] follows, or
        /// a refusal of its own.
        forwarded_to: Option<String>,
    },
}

/// The token we tag our own WHOX requests with, so a reply to somebody else's is ignored.
pub(crate) const WHOX_TOKEN: &str = "332";

/// The WHOX fields we ask for, in the order the reply returns them.
///
/// `t` is the token, then channel, user, host, nick, flags, account and realname.
pub(crate) const WHOX_FIELDS: &str = "%tcuhnfar";

/// Everything needed to fold one line into the model.
pub(crate) struct Context<'a> {
    pub(crate) model: &'a mut Model,
    pub(crate) isupport: &'a Isupport,
    pub(crate) wall_clock: &'a mut WallClock,
    /// The page of history being read, or `None` for live traffic.
    pub(crate) history: Option<&'a mut Page>,
    /// True for a line that a push brought.
    pub(crate) pushed: bool,
    /// The bots we know, which say what of an invocation is a password.
    #[cfg(feature = "obby")]
    pub(crate) bots: &'a crate::extensions::Bots,
    /// What encryption had to do with the line, for a private message.
    #[cfg(feature = "e2ee")]
    pub(crate) encryption: Option<crate::model::MessageEncryption>,
}

impl Context<'_> {
    fn casemapping(&self) -> Casemapping {
        self.isupport.casemapping()
    }

    fn fold(&self, name: &str) -> CaseFolded {
        self.isupport.fold(name)
    }

    /// When a line happened.
    ///
    /// `server-time` is authoritative. Without it we reuse the latest instant already seen rather
    /// than reading a clock, which keeps ordering stable and keeps this whole layer free of time.
    pub(crate) fn stamp(&mut self, line: &Line) -> u64 {
        let stamped = line
            .tag("time")
            .and_then(obby_proto::parse_server_time)
            .unwrap_or(self.wall_clock.latest_ms());
        if !self.pushed {
            self.wall_clock.saw(stamped);
        }
        stamped
    }

    fn is_me(&self, nick: &str) -> bool {
        self.casemapping().eq(&self.model.me.nick, nick)
    }

    fn sender(line: &Line) -> String {
        line.source
            .as_ref()
            .map_or_else(String::new, |source| source.name.clone())
    }

    /// One member of a channel as the model holds them now.
    fn member_changed(&self, channel: &CaseFolded, who: &CaseFolded) -> Option<ModelChange> {
        Some(ModelChange::MemberChanged {
            channel: self.model.channel(channel)?.name.clone(),
            member: Box::new(self.model.member(channel, who)?),
        })
    }

    /// Everywhere a change to one person shows: each channel we share, our conversation, and our own
    /// profile.
    pub(crate) fn person_changed(&self, who: &CaseFolded) -> Vec<ModelChange> {
        let mut changes: Vec<ModelChange> = self
            .model
            .channels()
            .filter_map(|(key, _)| self.member_changed(key, who))
            .collect();
        if let Some(person) = self.model.person(who)
            && (self.model.conversation(who).is_some() || self.is_me(&person.nick))
        {
            changes.push(ModelChange::PersonChanged {
                person: Box::new(person.clone()),
            });
        }
        changes
    }

    fn modes_changed(&self, channel: &CaseFolded) -> Option<ModelChange> {
        let channel = self.model.channel(channel)?;
        Some(ModelChange::ChannelModesChanged {
            channel: channel.name.clone(),
            modes: channel.modes.clone(),
            named_modes: channel.named_modes.clone(),
        })
    }
}

/// Fold one line into the model, returning what changed.
///
/// `None` means we do not model the line, and the host hears it raw. An empty list means we took
/// it in and a host has nothing to do yet, such as one line of a member list that has not ended.
pub(crate) fn apply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let command = line.command.to_ascii_uppercase();
    if ctx.history.is_some() {
        return messages::replayed(ctx, line, &command);
    }
    match command.as_str() {
        "PRIVMSG" | "NOTICE" => messages::message(ctx, line, &command),
        "TAGMSG" => messages::tagged(ctx, line),
        "JOIN" => join(ctx, line),
        "PART" => part(ctx, line),
        "QUIT" => quit(ctx, line),
        "KICK" => kick(ctx, line),
        "NICK" => nick(ctx, line),
        "RENAME" => rename_channel(ctx, line),
        "TOPIC" => topic(ctx, line),
        "MODE" => mode(ctx, line),
        "221" => our_modes(ctx, "", line.param(1)?),
        "324" => modes_reply(ctx, line),
        "331" | "332" => topic_reply(ctx, line),
        "333" => topic_author(ctx, line),
        "MARKREAD" => mark_read(ctx, line),
        "REDACT" => messages::redact(ctx, line),
        "301" => away_reply(ctx, line),
        "AWAY" | "ACCOUNT" | "CHGHOST" | "SETNAME" => Some(change_sender(ctx, line, &command)),
        // the server push and the reply to our own GET carry the same fields, one parameter apart
        "METADATA" => metadata(ctx, line, 0),
        // 760 is WHOIS surfacing metadata inline, with the same shape as a 761 reply
        "760" | "761" | "766" => metadata(ctx, line, 1),
        // one WHOIS reply, numeric by numeric, reported once when 318 closes it
        "276" | "307" | "311" | "312" | "313" | "317" | "318" | "319" | "320" | "330" | "335"
        | "338" | "344" | "378" | "379" | "569" | "671" => whois::numeric(ctx, line),
        "353" => names(ctx, line),
        "352" => who_reply(ctx, line),
        "354" => whox_reply(ctx, line),
        "366" | "315" => end_of_members(ctx, line),
        "PROP" => prop(ctx, line),
        "961" => prop_list(ctx, line),
        _ => None,
    }
}

fn join(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let name = line.param(0)?.to_string();
    let who = Context::sender(line);
    let folded = ctx.fold(&name);
    let is_me = ctx.is_me(&who);

    let mut recounted = None;
    if is_me {
        if ctx.model.channels().len() >= MAX_CHANNELS {
            ctx.model.channel(&folded)?;
        }
        let joined_ms = ctx.stamp(line);
        let channel = ctx.model.channel_or_insert(folded.clone(), &name);
        let mut chat = Chat::from(channel);
        if chat.starts(joined_ms) {
            recounted = Some(read_marker_moved(name.clone(), &chat));
        }
    }

    // only our own JOIN brings a channel into being. A server naming channels we are not in would
    // otherwise grow the model without limit, and every one of them would be a lie
    let key = ctx.isupport.fold(&who);
    ctx.model.channel(&folded)?;
    let person = ctx.model.person_or_insert(key.clone(), &who);
    person.nick = who;
    // extended-join carries the account on the JOIN itself, sparing us a WHO for it
    if let Some(account) = line.param(1) {
        person.account = Some(account.to_string()).filter(|name| name != "*");
    }
    if let Some(source) = line.source.as_ref().filter(|source| source.host.is_some()) {
        (person.username, person.host) = (source.user.clone(), source.host.clone());
    }
    person.bot |= line.tags.contains("bot");
    if let Some(channel) = ctx.model.channel_mut(&folded) {
        channel.member_or_insert(key.clone());
    }
    if is_me {
        let joined = ModelChange::ChannelJoined {
            channel: name,
            at_ms: line.tag("time").and_then(obby_proto::parse_server_time),
        };
        return Some([joined].into_iter().chain(recounted).collect());
    }
    let mut changes: Vec<ModelChange> = ctx.member_changed(&folded, &key).into_iter().collect();
    changes.extend(messages::channel_row(ctx, &folded, line));
    Some(changes)
}

fn part(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let name = line.param(0)?.to_string();
    let who = Context::sender(line);

    if ctx.is_me(&who) {
        return we_left(ctx, name, Parted::Left);
    }
    member_left(ctx, line, name, who)
}

fn we_left(ctx: &mut Context<'_>, channel: String, why: Parted) -> Option<Vec<ModelChange>> {
    ctx.model.remove_channel(&ctx.isupport.fold(&channel))?;
    ctx.model.forget_identities();
    Some(alloc::vec![ModelChange::ChannelParted { channel, why }])
}

/// Take one person out of one channel, for the reason the line gives.
fn member_left(
    ctx: &mut Context<'_>,
    line: &Line,
    channel: String,
    nick: String,
) -> Option<Vec<ModelChange>> {
    let (folded, who) = (ctx.fold(&channel), ctx.fold(&nick));
    ctx.model.channel_mut(&folded)?.members.remove(&who);
    let is_changed = ctx.model.forget_stranger(&who);
    let mut changes = alloc::vec![ModelChange::MemberLeft { channel, nick }];
    if is_changed {
        changes.extend(ctx.person_changed(&who));
    }
    changes.extend(messages::channel_row(ctx, &folded, line));
    Some(changes)
}

fn quit(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let who = Context::sender(line);
    let folded = ctx.fold(&who);
    let left = ctx.model.remove_everywhere(&folded);
    if left.is_empty() {
        return None;
    }
    let is_changed = ctx.model.forget_stranger(&folded);
    let mut changes: Vec<ModelChange> = left
        .iter()
        .filter_map(|key| ctx.model.channel(key))
        .map(|channel| ModelChange::MemberLeft {
            channel: channel.name.clone(),
            nick: who.clone(),
        })
        .collect();
    if is_changed {
        changes.extend(ctx.person_changed(&folded));
    }
    for channel in &left {
        changes.extend(messages::channel_row(ctx, channel, line));
    }
    Some(changes)
}

fn kick(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let name = line.param(0)?.to_string();
    let target = line.param(1)?.to_string();

    if ctx.is_me(&target) {
        let why = Parted::Kicked {
            by: Context::sender(line),
            reason: line.param(2).map(ToString::to_string),
        };
        return we_left(ctx, name, why);
    }
    member_left(ctx, line, name, target)
}

fn nick(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let to = line.param(0)?;
    let from = Context::sender(line);
    let is_merge = is_merge(ctx, &from, to);
    ctx.model.rename(ctx.isupport.casemapping(), &from, to);
    let mut changes = alloc::vec![ModelChange::NickChanged {
        from,
        to: to.to_string()
    }];
    if is_merge {
        changes.extend(counts(ctx, to));
    }
    let renamed = ctx.fold(to);
    let shared: Vec<CaseFolded> = ctx
        .model
        .channels()
        .filter(|(_, channel)| channel.members.contains_key(&renamed))
        .map(|(key, _)| key.clone())
        .collect();
    for channel in &shared {
        changes.extend(messages::channel_row(ctx, channel, line));
    }
    Some(changes)
}

/// Apply `RENAME <old> <new> [:<reason>]`, from `draft/channel-rename`.
fn rename_channel(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let (from, to) = (line.param(0)?, line.param(1)?);
    let is_merge = is_merge(ctx, from, to);
    if !ctx.model.rename_channel(ctx.casemapping(), from, to) {
        return None;
    }
    let mut changes = alloc::vec![ModelChange::ChannelRenamed {
        from: from.to_string(),
        to: to.to_string(),
    }];
    if is_merge {
        changes.extend(counts(ctx, to));
    }
    Some(changes)
}

/// True when we hold a chat under both names, so a rename makes them one.
fn is_merge(ctx: &Context<'_>, from: &str, to: &str) -> bool {
    let (from, to) = (ctx.fold(from), ctx.fold(to));
    from != to && ctx.model.log(&from).is_some() && ctx.model.log(&to).is_some()
}

/// What is unread in a chat now.
pub(crate) fn counts(ctx: &mut Context<'_>, name: &str) -> Option<ModelChange> {
    let chat = ctx.model.chat_mut(&ctx.isupport.fold(name))?;
    Some(read_marker_moved(name.to_string(), &chat))
}

/// The moment a numeric gives in seconds, in milliseconds since the Unix epoch.
pub(crate) fn time_ms(line: &Line, param: usize) -> Option<u64> {
    let seconds: u32 = line.param(param)?.parse().ok()?;
    Some(u64::from(seconds) * 1000)
}

fn topic(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(0)?);
    let at_ms = ctx.stamp(line);
    let channel = ctx.model.channel_mut(&folded)?;
    channel.topic = topic_text(line.param(1));
    channel.topic_by = Some(Context::sender(line));
    channel.topic_at_ms = Some(at_ms);
    let mut changes = alloc::vec![topic_changed(channel)];
    changes.extend(messages::channel_row(ctx, &folded, line));
    Some(changes)
}

/// `332 <client> <channel> :<topic>`, or `331` for a channel that has none.
fn topic_reply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(1)?);
    let topic = topic_text(line.param(2).filter(|_| !line.is("331")));
    let channel = ctx.model.channel_mut(&folded)?;
    if channel.topic != topic {
        (channel.topic_by, channel.topic_at_ms) = (None, None);
    }
    channel.topic = topic;
    Some(alloc::vec![topic_changed(channel)])
}

/// `333 <client> <channel> <who> <when>`, right after the topic itself.
fn topic_author(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(1)?);
    let channel = ctx.model.channel_mut(&folded)?;
    channel.topic_by = line.param(2)?.split('!').next().map(ToString::to_string);
    channel.topic_at_ms = time_ms(line, 3);
    Some(alloc::vec![topic_changed(channel)])
}

fn topic_text(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.is_empty())
        .map(ToString::to_string)
}

fn topic_changed(channel: &Channel) -> ModelChange {
    ModelChange::ChannelTopicChanged {
        channel: channel.name.clone(),
        topic: channel.topic.clone(),
        by: channel.topic_by.clone(),
        at_ms: channel.topic_at_ms,
    }
}

fn names(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    // `353 <nick> <symbol> <channel> :<names>`
    let folded = ctx.fold(line.param(2)?);
    ctx.model.channel(&folded)?;
    let entries: Vec<String> = line
        .trailing()
        .unwrap_or_default()
        .split_whitespace()
        .map(ToString::to_string)
        .collect();

    for entry in entries {
        let (prefixes, nick) = ctx.isupport.prefix().split(&entry);
        // userhost-in-names turns the entry into a full hostmask
        let (nick, address) = nick.split_once('!').unwrap_or((nick, ""));
        if nick.is_empty() {
            continue;
        }
        let address = address.split_once('@');
        let address = address.map(|(user, host)| (user.to_string(), host.to_string()));
        let (prefixes, nick, key) = (
            prefixes.to_string(),
            nick.to_string(),
            ctx.isupport.fold(nick),
        );
        let person = ctx.model.person_or_insert(key.clone(), &nick);
        person.nick.clone_from(&nick);
        if let Some((username, host)) = address {
            (person.username, person.host) = (Some(username), Some(host));
        }
        if let Some(channel) = ctx.model.channel_mut(&folded)
            && let Some(member) = channel.member_or_insert(key)
        {
            member.prefixes = prefixes;
        }
    }
    Some(Vec::new())
}

/// Report a member list once, when `366` ends a `NAMES` or `315` ends a `WHO`.
///
/// A `WHO` can also ask about one person, and then only that person changed.
fn end_of_members(ctx: &Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(1)?);
    if let Some(channel) = ctx.model.channel(&folded) {
        return Some(alloc::vec![ModelChange::MembersReset {
            channel: channel.name.clone(),
        }]);
    }
    let changes = ctx.person_changed(&folded);
    (!changes.is_empty()).then_some(changes)
}

/// Apply one metadata key to whoever it belongs to.
///
/// `offset` is where the target sits: a server push names it first, while a numeric reply puts our
/// own nick there and shifts everything along by one.
///
/// A key with no value is a deletion. `766` says the key is not set, which is the same thing.
fn metadata(ctx: &mut Context<'_>, line: &Line, offset: usize) -> Option<Vec<ModelChange>> {
    let (target, key) = (line.param(offset)?, line.param(offset + 1)?);
    // a target of `*` means us, which is how a server answers before it knows our nick
    let target = if target == "*" {
        ctx.model.me.nick.clone()
    } else {
        target.to_string()
    };
    let key = key.to_string();
    // `761` carries a visibility between the key and the value; `766` has neither
    let value = line
        .param(offset + 3)
        .filter(|_| !line.is("766"))
        .map(ToString::to_string);
    let folded = ctx.fold(&target);

    let apply = |held: &mut _| set_metadata(held, &key, value.as_deref());

    let is_held = if ctx.isupport.is_channel(&target) {
        apply(&mut ctx.model.channel_mut(&folded)?.metadata)
    } else {
        if ctx.is_me(&target) {
            apply(&mut ctx.model.me.metadata);
        }
        apply(&mut ctx.model.person_or_insert(folded, &target).metadata)
    };
    let change = is_held.then_some(ModelChange::MetadataChanged { target, key, value });
    Some(change.into_iter().collect())
}

/// Note what someone changed about themselves.
fn change_sender(ctx: &mut Context<'_>, line: &Line, command: &str) -> Vec<ModelChange> {
    let who = Context::sender(line);
    let param = |index| line.param(index).map(ToString::to_string);
    let account = param(0).filter(|name| name != "*");
    change_person(ctx, &who, |person| match command {
        "AWAY" => person.away = param(0),
        "ACCOUNT" => person.account = account,
        "CHGHOST" => (person.username, person.host) = (param(0), param(1)),
        _ => person.realname = param(0),
    })
}

/// `301 <client> <nick> :<message>`, which answers a message to someone away or is part of a WHOIS.
fn away_reply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let nick = line.param(1)?;
    let reason = line.param(2).map(ToString::to_string);
    let key = ctx.fold(nick);
    if let Some(record) = ctx.model.whois_mut(&key).filter(|record| !record.complete) {
        record.away.clone_from(&reason);
    }
    if ctx.model.person(&key).is_none() {
        return Some(Vec::new());
    }
    Some(change_person(ctx, nick, |person| person.away = reason))
}

/// Apply a change to someone, and report everywhere it shows.
fn change_person(
    ctx: &mut Context<'_>,
    who: &str,
    change: impl FnOnce(&mut Person),
) -> Vec<ModelChange> {
    let (key, is_me) = (ctx.fold(who), ctx.is_me(who));
    let me = &ctx.model.me;
    let us = is_me.then(|| (me.away.clone(), me.account.clone()));
    let person = ctx.model.person_or_insert(key.clone(), who);
    if let Some(us) = us {
        // a login says who we are before anything else names us
        (person.away, person.account) = us;
    }
    change(person);
    if is_me {
        let us = (person.away.clone(), person.account.clone());
        (ctx.model.me.away, ctx.model.me.account) = us;
    }
    ctx.person_changed(&key)
}

/// Record how far the server says we have read.
///
/// Another client of ours may have read further, and the server tells us so here.
fn mark_read(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let (target, marker) = (line.param(0)?, line.param(1)?);
    let marker = if marker == "*" {
        ReadMarker::NeverRead
    } else {
        let time = marker.strip_prefix("timestamp=").unwrap_or(marker);
        ReadMarker::At {
            time_ms: obby_proto::parse_server_time(time)?,
        }
    };
    move_marker(ctx, target, marker)
}

/// Move the marker of a chat, when we hold that chat and it is behind.
pub(crate) fn move_marker(
    ctx: &mut Context<'_>,
    target: &str,
    marker: ReadMarker,
) -> Option<Vec<ModelChange>> {
    let messages::Chat { key, name, .. } = messages::named(ctx, target);
    let mut chat = ctx.model.chat_mut(&key)?;
    Some(if chat.move_marker(marker) {
        alloc::vec![read_marker_moved(name, &chat)]
    } else {
        Vec::new()
    })
}

/// The name of a chat, as the model spells it when the model holds it.
pub(crate) fn name_of(ctx: &Context<'_>, target: &str) -> String {
    messages::named(ctx, target).name
}

pub(crate) fn read_marker_moved(target: String, chat: &Chat<'_>) -> ModelChange {
    let (read_marker, unread, mentions) = chat.unread();
    ModelChange::ReadMarkerMoved {
        target,
        read_marker,
        unread,
        mentions,
    }
}

/// Apply a plain `WHO` reply.
///
/// `352 <client> <channel> <user> <host> <server> <nick> <flags> :<hops> <realname>`. Nothing here
/// carries an account, which is why the WHOX form exists and why we ask for it when we can.
fn who_reply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    // the trailing parameter is a hop count and the realname, separated by a space
    let realname = line
        .trailing()
        .and_then(|trailing| trailing.split_once(' '))
        .map(|(_, realname)| realname.to_string());
    apply_who(
        ctx,
        WhoRow {
            channel: line.param(1)?,
            user: line.param(2)?,
            host: line.param(3)?,
            nick: line.param(5)?,
            flags: line.param(6)?,
            account: Account::Unknown,
            realname,
        },
    )
}

/// Apply a WHOX reply, which is the same information plus the account.
///
/// The field order follows what we ask for, so this only reads a reply carrying our own token.
fn whox_reply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    if line.param(1) != Some(WHOX_TOKEN) {
        return None;
    }
    let account = match line.param(7)? {
        "0" | "*" => Account::LoggedOut,
        account => Account::As(account.to_string()),
    };
    apply_who(
        ctx,
        WhoRow {
            channel: line.param(2)?,
            user: line.param(3)?,
            host: line.param(4)?,
            nick: line.param(5)?,
            flags: line.param(6)?,
            account,
            realname: line.param(8).map(ToString::to_string),
        },
    )
}

/// What one WHO or WHOX row says about somebody.
struct WhoRow<'a> {
    channel: &'a str,
    nick: &'a str,
    user: &'a str,
    host: &'a str,
    flags: &'a str,
    account: Account,
    realname: Option<String>,
}

/// What a reply says about somebody's account, which is not the same question as what it is.
///
/// A plain WHO carries no account field at all, and treating that as "logged out" would sign
/// everybody out every time we refreshed a member list.
enum Account {
    /// The reply did not say.
    Unknown,
    /// The reply said they are logged in as nobody.
    LoggedOut,
    /// The reply named an account.
    As(String),
}

/// Fold one WHO or WHOX row into the person and, when it names a channel, their membership.
///
/// The list ends with `315`, which is what we report, so one row changes nothing a host can see.
fn apply_who(ctx: &mut Context<'_>, row: WhoRow<'_>) -> Option<Vec<ModelChange>> {
    let key = ctx.fold(row.nick);
    let prefixes: String = row
        .flags
        .chars()
        .filter(|c| ctx.isupport.prefix().rank(*c).is_some())
        .collect();
    let away = row.flags.starts_with('G');

    let person = ctx.model.person_or_insert(key.clone(), row.nick);
    person.nick = row.nick.to_string();
    person.username = Some(row.user.to_string());
    person.host = Some(row.host.to_string());
    person.operator = row.flags.contains('*');
    person.bot = row.flags.contains('B');
    if let Some(realname) = row.realname {
        person.realname = Some(realname);
    }
    // WHO says only whether someone is away, never why, so an existing message is kept rather than
    // replaced with nothing
    if away {
        person.away.get_or_insert_with(String::new);
    } else {
        person.away = None;
    }
    match row.account {
        Account::Unknown => {}
        Account::LoggedOut => person.account = None,
        Account::As(account) => person.account = Some(account),
    }

    let folded = ctx.fold(row.channel);
    let channel = ctx.model.channel_mut(&folded)?;
    if let Some(member) = channel.member_or_insert(key) {
        member.prefixes = prefixes;
    }
    Some(Vec::new())
}

/// Apply a named mode change.
///
/// `PROP <target> (+name[=param] | -name)+`, for the modes that have no letter.
fn prop(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(0)?);
    let mut changes = apply_named(ctx, &folded, line.params.iter().skip(1).map(String::as_str))?;
    changes.extend(messages::channel_row(ctx, &folded, line));
    Some(changes)
}

/// Apply one line of a `PROP` listing, which reports state rather than a change.
///
/// `961 <client> <target> <name>[=<param>]...`, with no leading sign, so every entry is set.
fn prop_list(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(1)?);
    let entries: Vec<String> = line
        .params
        .iter()
        .skip(2)
        .flat_map(|param| param.split_whitespace())
        .map(|entry| alloc::format!("+{entry}"))
        .collect();
    apply_named(ctx, &folded, entries.iter().map(String::as_str))
}

/// Fold `+name[=param]` and `-name` entries into a channel's named modes.
///
/// `None` when we are not in the channel, so a server naming one we never joined does not bring it
/// into being.
fn apply_named<'a>(
    ctx: &mut Context<'_>,
    folded: &CaseFolded,
    entries: impl Iterator<Item = &'a str>,
) -> Option<Vec<ModelChange>> {
    let channel = ctx.model.channel_mut(folded)?;
    for entry in entries {
        if let Some(rest) = entry.strip_prefix('+') {
            let (name, param) = rest.split_once('=').map_or((rest, None), |(name, param)| {
                (name, Some(param.to_string()))
            });
            insert_within(&mut channel.named_modes, MAX_MODES, name.to_string(), param);
        } else if let Some(name) = entry.strip_prefix('-') {
            // a removal may still carry the parameter it is removing, which is not part of the name
            let name = name.split('=').next().unwrap_or(name);
            channel.named_modes.remove(name);
        }
    }
    Some(ctx.modes_changed(folded).into_iter().collect())
}

/// Apply a change to these modes of ours. `None` when we end up with the modes we had.
fn our_modes(ctx: &mut Context<'_>, held: &str, change: &str) -> Option<Vec<ModelChange>> {
    let mut modes = held.to_string();
    for change in obby_proto::parse_user_modes(change) {
        if !change.set {
            modes.retain(|mode| mode != change.mode);
        } else if !modes.contains(change.mode) && modes.chars().count() < MAX_MODES {
            modes.push(change.mode);
        }
    }
    let me = &mut ctx.model.me;
    (modes != me.modes).then(|| {
        me.modes.clone_from(&modes);
        alloc::vec![ModelChange::OurModesChanged { modes }]
    })
}

fn mode(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let target = line.param(0)?;
    if !ctx.isupport.is_channel(target) {
        let held = ctx.model.me.modes.clone();
        return our_modes(ctx, &held, line.param(1)?);
    }

    let folded = ctx.fold(target);
    ctx.model.channel(&folded)?;
    let args: Vec<String> = line.params.iter().skip(1).cloned().collect();
    let changes = parse_channel_modes(ctx.isupport, &args);
    let order = ctx.isupport.prefix().clone();

    let mut touched_modes = false;
    let mut touched_members = alloc::collections::BTreeSet::new();
    for change in changes {
        if change.membership {
            let Some(nick) = change.arg else { continue };
            let Some(prefix) = order.char_for_mode(change.mode) else {
                continue;
            };
            let key = ctx.isupport.fold(&nick);
            if let Some(member) = ctx
                .model
                .channel_mut(&folded)
                .and_then(|channel| channel.members.get_mut(&key))
            {
                if change.set {
                    member.grant(prefix, &order);
                } else {
                    member.revoke(prefix);
                }
                touched_members.insert(key);
            }
            continue;
        }
        if is_list_mode(ctx, change.mode) {
            continue;
        }
        let channel = ctx.model.channel_mut(&folded)?;
        touched_modes = true;
        if change.set {
            insert_within(&mut channel.modes, MAX_MODES, change.mode, change.arg);
        } else {
            channel.modes.remove(&change.mode);
        }
    }

    let mut changes: Vec<ModelChange> = touched_members
        .iter()
        .filter_map(|who| ctx.member_changed(&folded, who))
        .collect();
    if touched_modes {
        changes.extend(ctx.modes_changed(&folded));
    }
    changes.extend(messages::channel_row(ctx, &folded, line));
    Some(changes)
}

/// True for a letter that puts a mask on a list, such as a ban, and sets no mode of the channel.
fn is_list_mode(ctx: &Context<'_>, mode: char) -> bool {
    ctx.isupport.chanmodes().list.contains(mode)
}

/// `324 <client> <channel> <modes> [<argument>...]`, which is every mode the channel has.
fn modes_reply(ctx: &mut Context<'_>, line: &Line) -> Option<Vec<ModelChange>> {
    let folded = ctx.fold(line.param(1)?);
    let modes = parse_channel_modes(ctx.isupport, line.params.get(2..)?)
        .into_iter()
        .filter(|change| change.set && !change.membership && !is_list_mode(ctx, change.mode))
        .map(|change| (change.mode, change.arg))
        .take(MAX_MODES)
        .collect();
    let channel = ctx.model.channel_mut(&folded)?;
    channel.modes = modes;
    channel.has_all_modes = true;
    Some(ctx.modes_changed(&folded).into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LinkEncryption, MessageKind, WhoisSession};

    pub(super) struct Harness {
        pub(super) model: Model,
        pub(super) isupport: Isupport,
        wall_clock: WallClock,
    }

    impl Harness {
        pub(super) fn new() -> Self {
            let mut isupport = Isupport::default();
            isupport.apply("CHANTYPES=#^$");
            isupport.apply("PREFIX=(qaohv)~&@%+");
            isupport.apply("CHANMODES=beI,k,l,imnpst");
            let mut model = Model::default();
            model.me.nick = "me".to_string();
            let mut wall_clock = WallClock::default();
            wall_clock.saw(1000);
            Self {
                model,
                isupport,
                wall_clock,
            }
        }

        /// Put us in a channel, which is the only thing that brings one into being.
        pub(super) fn joined(mut self, channel: &str) -> Self {
            self.feed(&alloc::format!(":me!u@h JOIN {channel}"));
            self
        }

        pub(super) fn feed(&mut self, raw: &str) -> Vec<ModelChange> {
            let line = Line::parse(raw).expect("the test line should parse");
            #[cfg(feature = "obby")]
            let bots = crate::extensions::Bots::default();
            let mut ctx = Context {
                #[cfg(feature = "obby")]
                bots: &bots,
                model: &mut self.model,
                isupport: &self.isupport,
                wall_clock: &mut self.wall_clock,
                history: None,
                pushed: false,
                #[cfg(feature = "e2ee")]
                encryption: None,
            };
            apply(&mut ctx, &line).unwrap_or_default()
        }

        pub(super) fn channel(&self, name: &str) -> &crate::model::Channel {
            self.model
                .channel(&self.isupport.fold(name))
                .expect("the channel should exist")
        }

        fn has_member(&self, channel: &str, nick: &str) -> bool {
            let key = self.isupport.fold(nick);
            self.channel(channel).members.contains_key(&key)
        }

        fn person(&self, nick: &str) -> &crate::model::Person {
            self.model
                .person(&self.isupport.fold(nick))
                .expect("we should know this person")
        }

        pub(super) fn conversation(&self, nick: &str) -> &crate::model::Conversation {
            self.model
                .conversation(&self.isupport.fold(nick))
                .expect("the conversation should exist")
        }
    }

    impl Harness {
        fn whois(&self, nick: &str) -> &crate::model::Whois {
            self.model
                .whois(&self.isupport.fold(nick))
                .expect("the whois record should exist")
        }
    }

    #[test]
    fn a_whois_reply_is_reported_once_it_is_whole() {
        let mut h = Harness::new();
        for line in [
            ":s 311 me bob ident host.example * :Bob Smith",
            ":s 312 me bob irc.example.org :ObbyIRCd",
            ":s 313 me bob :is an IRC Operator",
            ":s 378 me bob :is connecting from *@host.example 172.18.0.1",
            ":s 671 me bob :is using a Secure Connection",
            ":s 379 me bob :is using modes +iwx ",
            ":s 307 me bob :is identified for this nick",
            ":s 319 me bob :~@#obby +#other",
            ":s 330 me bob bob_acct :is logged in as",
            ":s 317 me bob 42 1787477054 :seconds idle, signon time",
        ] {
            assert!(
                h.feed(line).is_empty(),
                "a partial record would redraw the card once per numeric"
            );
        }

        let changes = h.feed(":s 318 me bob :End of /WHOIS list.");
        assert!(
            matches!(changes.first(), Some(ModelChange::WhoisReceived { nick, whois }) if nick == "bob" && whois.as_ref().is_some_and(|whois| whois.complete))
        );

        let whois = h.whois("BOB");
        assert_eq!(whois.username.as_deref(), Some("ident"));
        assert_eq!(whois.host.as_deref(), Some("host.example"));
        assert_eq!(whois.realname.as_deref(), Some("Bob Smith"));
        assert_eq!(whois.server.as_deref(), Some("irc.example.org"));
        assert_eq!(whois.server_info.as_deref(), Some("ObbyIRCd"));
        assert_eq!(whois.operator.as_deref(), Some("is an IRC Operator"));
        assert_eq!(whois.account.as_deref(), Some("bob_acct"));
        assert_eq!(whois.channels, ["~@#obby", "+#other"]);
        assert_eq!(whois.modes.as_deref(), Some("+iwx"));
        assert_eq!(whois.notes, ["is identified for this nick"]);
        let text = |text: &str| Some(text.to_string());
        assert_eq!(
            whois.sessions,
            [WhoisSession {
                host: text("*@host.example"),
                ip: text("172.18.0.1"),
                encryption: LinkEncryption::Encrypted {
                    text: "is using a Secure Connection".to_string(),
                },
                idle_s: Some(42),
                signon_ms: Some(1_787_477_054_000),
                ..WhoisSession::default()
            }]
        );
        assert!(whois.complete);
    }

    #[test]
    fn a_link_the_server_says_nothing_about_is_not_a_plain_one() {
        let mut h = Harness::new();
        h.feed(":s 317 me bob 42 1787477054 :seconds idle, signon time");
        h.feed(":s 320 me bob :is connected from 3 sessions");
        h.feed(":s 320 me bob :is connected from the moon");
        let whois = h.whois("bob");
        assert_eq!(whois.sessions[0].encryption, LinkEncryption::Unknown);
        assert_eq!(whois.session_count, Some(3));
        assert_eq!(whois.notes, ["is connected from the moon"]);
    }

    #[test]
    fn a_time_no_host_can_count_is_left_out() {
        let mut h = Harness::new();
        h.feed(
            ":s 317 me bob 18446744073709551615 18446744073709551615 :seconds idle, signon time",
        );
        assert_eq!(h.whois("bob").sessions, [WhoisSession::default()]);
    }

    #[test]
    fn a_second_whois_replaces_the_first_rather_than_merging_into_it() {
        let mut h = Harness::new();
        h.feed(":s 313 me bob :is an IRC Operator");
        h.feed(":s 671 me bob :is using a Secure Connection");
        h.feed(":s 318 me bob :End of /WHOIS list.");

        h.feed(":s 311 me bob ident host.example * :Bob Smith");
        h.feed(":s 318 me bob :End of /WHOIS list.");
        let whois = h.whois("bob");
        assert_eq!(
            whois.operator, None,
            "a deopered user sends no 313 to say they lost it"
        );
        assert_eq!(whois.sessions, []);
    }

    #[test]
    fn an_end_that_no_whois_waits_for_says_nothing() {
        let mut h = Harness::new();
        assert_eq!(h.feed(":s 318 me nobody :End of /WHOIS list."), []);
        h.feed(":s 311 me bob u host.example * :Bob");
        assert_eq!(h.feed(":s 318 me bob :End of /WHOIS list.").len(), 1);
        assert_eq!(h.feed(":s 318 me bob :End of /WHOIS list."), []);
    }

    #[test]
    fn a_338_names_the_host_in_its_own_parameter() {
        let mut h = Harness::new();
        let host = |h: &Harness, nick: &str| {
            let session = h.whois(nick).sessions.first().cloned().unwrap_or_default();
            (session.host, session.ip)
        };
        h.feed(":s 338 me bob real.host.example :actually using host");
        assert_eq!(host(&h, "bob"), (Some("real.host.example".into()), None));
        h.feed(":s 338 me amy ~u@a.example 172.21.0.1 :Actual user@host, Actual IP");
        let both = (Some("~u@a.example".into()), Some("172.21.0.1".into()));
        assert_eq!(host(&h, "amy"), both);
    }

    #[test]
    fn a_rename_moves_the_channel_and_keeps_what_is_in_it() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby");
        h.feed(":bob!u@h PRIVMSG #obby :hello");

        let changes = h.feed(":s RENAME #obby #obby-world :tidying up");
        assert!(
            matches!(changes.first(), Some(ModelChange::ChannelRenamed { from, to }) if from == "#obby" && to == "#obby-world")
        );
        assert!(
            h.model.channel(&h.isupport.fold("#obby")).is_none(),
            "the old name must not still resolve"
        );
        let renamed = h.channel("#obby-world");
        assert_eq!(renamed.name, "#obby-world");
        assert!(renamed.members.contains_key(&h.isupport.fold("bob")));
        assert_eq!(renamed.log.last().map(|m| m.text.as_str()), Some("hello"));
    }

    #[test]
    fn a_rename_of_a_channel_we_are_not_in_changes_nothing() {
        let mut h = Harness::new();
        assert_eq!(
            h.feed(":s RENAME #theirs #theirs-too"),
            [] as [ModelChange; 0]
        );
        assert_eq!(h.model.channels().count(), 0);
    }

    #[test]
    fn a_message_to_a_channel_we_never_joined_invents_nothing() {
        let mut h = Harness::new();
        assert_eq!(
            h.feed(":bob!u@h PRIVMSG #ghost :hello"),
            [] as [ModelChange; 0]
        );
        assert_eq!(
            h.model.channels().count(),
            0,
            "a server naming channels we are not in would otherwise grow the model without limit"
        );
    }

    #[test]
    fn a_channel_message_lands_in_that_channel() {
        let mut h = Harness::new().joined("#obby");
        let changes = h.feed(":bob!u@h PRIVMSG #obby :hello");
        assert!(
            matches!(changes.first(), Some(ModelChange::MessageAdded { target, .. }) if target == "#obby")
        );
        let message = h.channel("#obby").log.last().expect("a message");
        assert_eq!(message.text, "hello");
        assert_eq!(message.sender, "bob");
        assert!(!message.own);
    }

    #[test]
    fn a_private_message_is_filed_under_the_sender_not_under_us() {
        let mut h = Harness::new();
        h.feed(":bob!u@h PRIVMSG me :psst");
        assert_eq!(h.conversation("bob").log.len(), 1);
        assert!(
            h.model.conversation(&h.isupport.fold("me")).is_none(),
            "a conversation named after ourselves would be nobody"
        );
    }

    #[test]
    fn our_own_private_message_is_filed_under_who_we_sent_it_to() {
        let mut h = Harness::new();
        h.feed(":me!u@h PRIVMSG bob :hi there");
        let message = h.conversation("bob").log.last().expect("a message");
        assert!(message.own);
        assert_eq!(message.text, "hi there");
    }

    #[test]
    fn joining_creates_the_channel_and_others_joining_add_members() {
        let mut h = Harness::new();
        assert_eq!(
            h.feed(":me!u@h JOIN #obby"),
            [ModelChange::ChannelJoined {
                channel: "#obby".to_string(),
                at_ms: None,
            }]
        );
        h.feed(":bob!u@h JOIN #obby");
        assert!(h.has_member("#obby", "me") && h.has_member("#obby", "bob"));
        assert_eq!(h.person("bob").nick.as_str(), "bob");
    }

    #[test]
    fn joining_has_the_time_the_server_gives_it() {
        let mut h = Harness::new();
        let joined = h.feed("@time=2026-09-06T10:00:00.000Z :me!u@h JOIN #obby");
        assert_eq!(
            joined,
            [ModelChange::ChannelJoined {
                channel: "#obby".to_string(),
                at_ms: Some(1_788_688_800_000),
            }]
        );
    }

    #[test]
    fn extended_join_carries_the_account_without_a_who() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby alice :Bob");
        assert_eq!(h.person("bob").account.as_deref(), Some("alice"));
    }

    #[test]
    fn an_unauthenticated_join_records_no_account() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby * :Bob");
        assert_eq!(
            h.person("bob").account,
            None,
            "a star means logged in as nobody"
        );
    }

    #[test]
    fn leaving_forgets_the_channel_but_someone_else_leaving_does_not() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby");
        h.feed(":bob!u@h PART #obby :bye");
        assert!(!h.has_member("#obby", "bob"));

        h.feed(":me!u@h PART #obby :bye");
        assert!(h.model.channel(&h.isupport.fold("#obby")).is_none());
    }

    #[test]
    fn being_kicked_forgets_the_channel() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby");
        h.feed(":op!u@h KICK #obby bob :rude");
        assert!(!h.has_member("#obby", "bob"));

        h.feed(":op!u@h KICK #obby me :rude");
        assert!(h.model.channel(&h.isupport.fold("#obby")).is_none());
    }

    #[test]
    fn a_quit_reports_every_channel_they_were_in() {
        let mut h = Harness::new().joined("#a").joined("#b");
        for name in ["#a", "#b"] {
            h.feed(&alloc::format!(":bob!u@h JOIN {name}"));
        }
        let changes = h.feed(":bob!u@h QUIT :gone");
        let left = |channel: &str| ModelChange::MemberLeft {
            channel: channel.to_string(),
            nick: "bob".to_string(),
        };
        assert!(changes.contains(&left("#a")) && changes.contains(&left("#b")));
        assert!(!h.has_member("#a", "bob") && !h.has_member("#b", "bob"));
    }

    #[test]
    fn a_rename_follows_the_servers_casemapping() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":[bob]!u@h JOIN #obby");
        h.feed(":[bob]!u@h NICK {BOB}");
        let channel = h.channel("#obby");
        assert_eq!(
            channel.members.len(),
            2,
            "rfc1459 folds braces onto brackets, so this is one person besides us"
        );
        assert!(channel.members.contains_key(&h.isupport.fold("{bob}")));
        assert_eq!(h.person("{bob}").nick, "{BOB}");
    }

    #[test]
    fn names_splits_prefixes_and_hostmasks() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 353 me = #obby :~&@alice +bob carol!u@host");
        let channel = h.channel("#obby");
        assert_eq!(channel.members.len(), 4);
        assert_eq!(
            channel
                .members
                .get(&h.isupport.fold("alice"))
                .map(|m| m.prefixes.as_str()),
            Some("~&@")
        );
        assert_eq!(
            channel
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("+")
        );
        assert!(
            channel.members.contains_key(&h.isupport.fold("carol")),
            "userhost-in-names must not become part of the nick"
        );
    }

    #[test]
    fn a_join_and_names_say_the_address_of_a_person() {
        let mut h = Harness::new().joined("#obby");
        let address = |h: &Harness, nick: &str| {
            let person = h.person(nick);
            (person.username.clone(), person.host.clone())
        };
        let known = |user: &str, host: &str| (Some(user.to_string()), Some(host.to_string()));
        h.feed(":s 353 me = #obby :@amy!a@one.example bob");
        assert_eq!(address(&h, "amy"), known("a", "one.example"));
        assert_eq!(address(&h, "bob"), (None, None));
        h.feed(":bob!~b@two.example JOIN #obby");
        assert_eq!(address(&h, "bob"), known("~b", "two.example"));
        h.feed(":bob!~b@two.example CHGHOST b cloak.example");
        h.feed(":s 353 me = #obby :bob");
        assert_eq!(address(&h, "bob"), known("b", "cloak.example"));
    }

    #[test]
    fn a_new_person_does_not_inherit_the_address_or_the_login_of_an_old_one() {
        for gone in [
            ":bob!u@old.example QUIT",
            ":bob!u@old.example PART #obby",
            ":me!u@h PART #obby",
        ] {
            let mut h = Harness::new().joined("#obby");
            h.feed(":bob!u@old.example JOIN #obby bobby :Bob");
            h.feed(":bob!u@old.example PRIVMSG me :hi");
            let changes = h.feed(gone);
            assert_eq!(h.person("bob").host, None, "after {gone}");
            assert_eq!(h.person("bob").username, None, "after {gone}");
            let tells = |change: &ModelChange| matches!(change, ModelChange::PersonChanged { person } if person.host.is_none());
            assert!(
                gone.contains("me!") || changes.iter().any(tells),
                "{changes:?}"
            );

            h.feed(":me!u@h JOIN #obby");
            h.feed(":bob JOIN #obby * :Somebody");
            assert_eq!(h.person("bob").host, None);
            assert_eq!(h.person("bob").account, None);
        }
    }

    #[test]
    fn a_membership_mode_moves_a_prefix_and_a_channel_mode_does_not() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby");
        h.feed(":op!u@h MODE #obby +o bob");
        assert_eq!(
            h.channel("#obby")
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("@")
        );

        h.feed(":op!u@h MODE #obby +b nuisance!*@*");
        assert_eq!(
            h.channel("#obby")
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("@"),
            "a ban must not consume the nick argument of a membership mode"
        );

        h.feed(":op!u@h MODE #obby -o bob");
        assert_eq!(
            h.channel("#obby")
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("")
        );
    }

    #[test]
    fn our_own_user_modes_accumulate() {
        let mut h = Harness::new();
        h.feed(":s MODE me +iw");
        assert_eq!(h.model.me.modes, "iw");
        h.feed(":s MODE me -i");
        assert_eq!(h.model.me.modes, "w");
    }

    #[test]
    fn the_topic_arrives_from_a_command_or_a_numeric() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 332 me #obby :from the numeric");
        assert_eq!(
            h.channel("#obby").topic.as_deref(),
            Some("from the numeric")
        );
        h.feed(":bob!u@h TOPIC #obby :from the command");
        assert_eq!(
            h.channel("#obby").topic.as_deref(),
            Some("from the command")
        );
        assert_eq!(h.channel("#obby").topic_by.as_deref(), Some("bob"));
    }

    #[test]
    fn clearing_the_topic_leaves_none_rather_than_an_empty_string() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h TOPIC #obby :something");
        h.feed(":bob!u@h TOPIC #obby :");
        assert_eq!(h.channel("#obby").topic, None);
    }

    #[test]
    fn server_time_decides_when_a_message_happened() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@time=2026-09-06T10:00:00.000Z :bob!u@h PRIVMSG #obby :stamped");
        let message = h.channel("#obby").log.last().expect("a message");
        assert_eq!(message.key.time_ms, 1_788_688_800_000);
    }

    #[test]
    fn an_unstamped_line_reuses_the_latest_instant_seen() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@time=2026-09-06T10:00:00.000Z :bob!u@h PRIVMSG #obby :stamped");
        h.feed(":bob!u@h PRIVMSG #obby :unstamped");
        let messages: Vec<u64> = h
            .channel("#obby")
            .log
            .iter()
            .map(|m| m.key.time_ms)
            .collect();
        assert_eq!(
            messages,
            [1_788_688_800_000, 1_788_688_800_000],
            "an unstamped line must not sort back before the stamped ones"
        );
    }

    #[test]
    fn a_ctcp_keeps_its_command_and_loses_its_wrapper() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h PRIVMSG #obby :\u{1}ACTION waves\u{1}");
        let message = h.channel("#obby").log.last().expect("a message");
        assert_eq!(
            message.kind,
            MessageKind::Ctcp {
                command: "ACTION".to_string()
            }
        );
        assert_eq!(message.text, "waves");
    }

    #[test]
    fn both_spellings_of_the_reply_tag_are_accepted() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@+reply=abc :bob!u@h PRIVMSG #obby :one");
        h.feed("@+draft/reply=def :bob!u@h PRIVMSG #obby :two");
        let replies: Vec<Option<&str>> = h
            .channel("#obby")
            .log
            .iter()
            .map(|m| m.reply_to.as_deref())
            .collect();
        assert_eq!(
            replies,
            [Some("abc"), Some("def")],
            "the server sends one spelling from filehost and the other from pushbot"
        );
    }

    #[test]
    fn a_repeated_msgid_is_only_stored_once() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=x1 :bob!u@h PRIVMSG #obby :hello");
        h.feed("@msgid=x1 :bob!u@h PRIVMSG #obby :hello");
        assert_eq!(h.channel("#obby").log.len(), 1);
    }

    #[test]
    fn a_channel_message_counts_as_unread_and_a_mention_only_when_it_names_us() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h PRIVMSG #obby :morning all");
        assert_eq!(
            (h.channel("#obby").unread, h.channel("#obby").mentions),
            (1, 0)
        );

        h.feed(":bob!u@h PRIVMSG #obby :me: got a second?");
        assert_eq!(
            (h.channel("#obby").unread, h.channel("#obby").mentions),
            (2, 1)
        );
    }

    #[test]
    fn our_own_words_are_never_unread() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":me!u@h PRIVMSG #obby :me talking about me");
        assert_eq!(
            (h.channel("#obby").unread, h.channel("#obby").mentions),
            (0, 0)
        );
    }

    #[test]
    fn every_private_message_is_addressed_to_us_by_existing() {
        let mut h = Harness::new();
        h.feed(":bob!u@h PRIVMSG me :no nick needed");
        assert_eq!(h.conversation("bob").unread, 1);
    }

    #[test]
    fn the_server_confirming_a_read_marker_clears_what_it_covers() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h PRIVMSG #obby :me: hello");
        assert_eq!(
            (h.channel("#obby").unread, h.channel("#obby").mentions),
            (1, 1)
        );

        let changes = h.feed(":s MARKREAD #OBBY timestamp=2026-09-06T10:00:00.000Z");
        let read_marker = ReadMarker::At {
            time_ms: 1_788_688_800_000,
        };
        assert_eq!(
            changes,
            [ModelChange::ReadMarkerMoved {
                target: "#obby".to_string(),
                read_marker,
                unread: 0,
                mentions: 0,
            }]
        );
        assert_eq!(
            (h.channel("#obby").unread, h.channel("#obby").mentions),
            (0, 0)
        );
        assert_eq!(h.channel("#obby").read_marker, read_marker);
    }

    #[test]
    fn a_reaction_attaches_to_the_message_rather_than_becoming_one() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :something");
        let changes = h.feed("@+draft/react=👍;+draft/reply=m1 :carol!u@h TAGMSG #obby");
        assert_eq!(
            changes,
            [ModelChange::MessageEdited {
                target: "#obby".to_string(),
                msgid: "m1".to_string(),
                edit: MessageEdit::React {
                    by: "carol".to_string(),
                    emoji: "👍".to_string(),
                    username: Some("u".to_string()),
                    host: Some("h".to_string()),
                },
            }]
        );
        assert_eq!(
            h.channel("#obby").log.len(),
            1,
            "a reaction is not a message in the log"
        );
        let message = h.channel("#obby").log.get("m1").expect("the message");
        assert_eq!(
            message.reactions.get("👍").map(Vec::as_slice),
            Some(&["carol".to_string()][..])
        );
    }

    #[test]
    fn reacting_twice_counts_once_and_taking_it_back_removes_it() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :something");
        h.feed("@+draft/react=👍;+reply=m1 :carol!u@h TAGMSG #obby");
        h.feed("@+draft/react=👍;+reply=m1 :carol!u@h TAGMSG #obby");
        assert_eq!(
            h.channel("#obby")
                .log
                .get("m1")
                .expect("message")
                .reactions
                .get("👍")
                .map(Vec::len),
            Some(1)
        );

        h.feed("@+draft/unreact=👍;+reply=m1 :carol!u@h TAGMSG #obby");
        assert!(
            h.channel("#obby")
                .log
                .get("m1")
                .expect("message")
                .reactions
                .is_empty(),
            "the last reactor leaving takes the emoji with them"
        );
    }

    #[test]
    fn a_redaction_marks_the_message_and_keeps_what_it_said() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :regrettable");
        let changes = h.feed(":op!u@h REDACT #obby m1 :spam");
        assert_eq!(
            changes.first(),
            Some(&ModelChange::MessageEdited {
                target: "#obby".to_string(),
                msgid: "m1".to_string(),
                edit: MessageEdit::Redact {
                    by: "op".to_string(),
                    reason: Some("spam".to_string()),
                },
            })
        );
        let message = h.channel("#obby").log.get("m1").expect("the message stays");
        assert!(message.redacted.is_some());
        assert_eq!(
            message.text, "regrettable",
            "discarding the content leaves no way to show who deleted what"
        );
    }

    #[test]
    fn going_away_shows_on_every_member_list_they_are_in() {
        let mut h = Harness::new().joined("#a").joined("#b");
        h.feed(":bob!u@h JOIN #a");
        h.feed(":bob!u@h JOIN #b");
        h.feed(":bob!u@h AWAY :back later");
        for name in ["#a", "#b"] {
            assert!(
                h.channel(name)
                    .members
                    .contains_key(&h.isupport.fold("bob"))
            );
        }
        assert_eq!(
            h.person("bob").away.as_deref(),
            Some("back later"),
            "away is recorded once, not once per channel"
        );

        h.feed(":bob!u@h AWAY");
        assert_eq!(
            h.model
                .person(&h.isupport.fold("bob"))
                .and_then(|p| p.away.as_deref()),
            None
        );
    }

    #[test]
    fn logging_into_an_account_updates_everywhere_they_are() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby");
        h.feed(":bob!u@h ACCOUNT alice");
        assert_eq!(
            h.model
                .person(&h.isupport.fold("bob"))
                .and_then(|p| p.account.as_deref()),
            Some("alice")
        );

        h.feed(":bob!u@h ACCOUNT *");
        assert_eq!(
            h.model
                .person(&h.isupport.fold("bob"))
                .and_then(|p| p.account.as_deref()),
            None,
            "a star means logged out"
        );
    }

    #[test]
    fn our_own_away_and_account_land_on_us() {
        let mut h = Harness::new();
        h.feed(":me!u@h AWAY :lunch");
        assert_eq!(h.model.me.away.as_deref(), Some("lunch"));
        h.feed(":me!u@h ACCOUNT myaccount");
        assert_eq!(h.model.me.account.as_deref(), Some("myaccount"));
    }

    #[test]
    fn a_new_host_leaves_us_logged_in() {
        let mut h = Harness::new();
        h.model.me.account = Some("myaccount".to_string());
        h.feed(":me!u@h CHGHOST u cloaked");
        assert_eq!(h.model.me.account.as_deref(), Some("myaccount"));
    }

    #[test]
    fn metadata_about_a_person_is_held_once_for_them() {
        let mut h = Harness::new().joined("#a").joined("#b");
        h.feed(":bob!u@h JOIN #a");
        h.feed(":bob!u@h JOIN #b");
        let changes = h.feed(":s METADATA bob display-name * :Bobby Tables");
        assert_eq!(
            changes,
            [ModelChange::MetadataChanged {
                target: "bob".to_string(),
                key: "display-name".to_string(),
                value: Some("Bobby Tables".to_string()),
            }]
        );
        assert_eq!(
            h.person("bob")
                .metadata
                .get("display-name")
                .map(String::as_str),
            Some("Bobby Tables"),
            "one person, one record, however many channels we share"
        );
    }

    #[test]
    fn a_key_with_no_value_clears_it() {
        let mut h = Harness::new();
        h.feed(":s METADATA bob avatar * :https://example.org/a.png");
        assert!(h.person("bob").metadata.contains_key("avatar"));
        h.feed(":s METADATA bob avatar *");
        assert!(
            !h.person("bob").metadata.contains_key("avatar"),
            "a push with no value is how the server deletes a key"
        );
    }

    #[test]
    fn the_not_set_reply_clears_a_key_too() {
        let mut h = Harness::new();
        h.feed(":s 761 me bob color * :#ff0000");
        assert_eq!(
            h.person("bob").metadata.get("color").map(String::as_str),
            Some("#ff0000")
        );
        h.feed(":s 766 me bob color :no matching key");
        assert!(!h.person("bob").metadata.contains_key("color"));
    }

    #[test]
    fn a_numeric_reply_reads_past_our_own_nick() {
        let mut h = Harness::new();
        h.feed(":s 761 me bob display-name * :Bobby");
        assert_eq!(
            h.person("bob")
                .metadata
                .get("display-name")
                .map(String::as_str),
            Some("Bobby"),
            "the numeric puts our nick first, so the target is one parameter along"
        );
    }

    #[test]
    fn channel_metadata_lands_on_the_channel_not_on_a_person() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s METADATA #obby avatar * :https://example.org/c.png");
        assert_eq!(
            h.channel("#obby")
                .metadata
                .get("avatar")
                .map(String::as_str),
            Some("https://example.org/c.png")
        );
        assert!(h.model.person(&h.isupport.fold("#obby")).is_none());
    }

    #[test]
    fn a_star_target_means_us() {
        let mut h = Harness::new();
        h.feed(":s METADATA * display-name * :LocalUser Myself");
        assert_eq!(
            h.model.me.metadata.get("display-name").map(String::as_str),
            Some("LocalUser Myself")
        );
    }

    #[cfg(feature = "obby")]
    #[test]
    fn a_link_preview_attaches_to_its_message_instead_of_becoming_one() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :look at https://example.org");
        h.feed(
            "@+reply=m1;obsidianirc/link-preview-title=Example;obsidianirc/link-preview-snippet=A\\spage :s TAGMSG #obby",
        );
        assert_eq!(
            h.channel("#obby").log.len(),
            1,
            "the preview arrives long after the message, and must not become a second one"
        );
        let preview = h
            .channel("#obby")
            .log
            .get("m1")
            .expect("the message")
            .link_preview
            .as_ref()
            .expect("a preview");
        assert_eq!(preview.title, "Example");
        assert_eq!(preview.snippet.as_deref(), Some("A page"));
    }

    #[cfg(feature = "obby")]
    #[test]
    fn a_preview_for_a_message_we_never_saw_is_dropped() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@+reply=gone;obsidianirc/link-preview-title=Example :s TAGMSG #obby");
        assert_eq!(
            h.channel("#obby").log.len(),
            0,
            "there is nothing to attach it to, and it is not a message of its own"
        );
    }

    #[test]
    fn a_who_reply_fills_in_who_someone_actually_is() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 352 me #obby ident host.example irc.example bob H@ :0 Bob Smith");
        let person = h.person("bob");
        assert_eq!(person.username.as_deref(), Some("ident"));
        assert_eq!(person.host.as_deref(), Some("host.example"));
        assert_eq!(person.realname.as_deref(), Some("Bob Smith"));
        assert_eq!(person.away, None, "H means here");
        assert_eq!(
            h.channel("#obby")
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("@")
        );
    }

    #[test]
    fn a_plain_who_never_signs_anybody_out() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h JOIN #obby alice_acct :Bob");
        assert_eq!(h.person("bob").account.as_deref(), Some("alice_acct"));

        h.feed(":s 352 me #obby ident host.example irc.example bob H :0 Bob");
        assert_eq!(
            h.person("bob").account.as_deref(),
            Some("alice_acct"),
            "a plain WHO carries no account field, which is not the same as an empty one"
        );
    }

    #[test]
    fn a_whox_reply_carries_the_account() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 354 me 332 #obby ident host.example bob H+ alice_acct :Bob Smith");
        let person = h.person("bob");
        assert_eq!(person.account.as_deref(), Some("alice_acct"));
        assert_eq!(person.realname.as_deref(), Some("Bob Smith"));
        assert_eq!(
            h.channel("#obby")
                .members
                .get(&h.isupport.fold("bob"))
                .map(|m| m.prefixes.as_str()),
            Some("+")
        );
    }

    #[test]
    fn a_whox_reply_can_sign_somebody_out() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 354 me 332 #obby ident host bob H acct :Bob");
        assert!(h.person("bob").account.is_some());
        h.feed(":s 354 me 332 #obby ident host bob H 0 :Bob");
        assert_eq!(
            h.person("bob").account,
            None,
            "a zero in the account field is how WHOX spells logged out"
        );
    }

    #[test]
    fn a_whox_reply_to_somebody_elses_request_is_ignored() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 354 me 999 #obby ident host bob H acct :Bob");
        assert!(
            h.model.person(&h.isupport.fold("bob")).is_none(),
            "the token is what tells our reply apart from another client's"
        );
    }

    #[test]
    fn who_reports_away_and_operator_and_bot_flags() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 352 me #obby ident host irc bob G*B@ :0 Bob");
        let person = h.person("bob");
        assert!(person.away.is_some(), "G means gone");
        assert!(person.operator);
        assert!(person.bot);
    }

    #[test]
    fn coming_back_from_away_clears_it_but_going_away_keeps_a_known_reason() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h AWAY :at lunch");
        h.feed(":s 352 me #obby ident host irc bob G :0 Bob");
        assert_eq!(
            h.person("bob").away.as_deref(),
            Some("at lunch"),
            "WHO says only that they are away, so a reason we already have survives"
        );
        h.feed(":s 352 me #obby ident host irc bob H :0 Bob");
        assert_eq!(h.person("bob").away, None);
    }

    #[test]
    fn a_named_mode_is_recorded_by_its_name_not_its_letter() {
        let mut h = Harness::new().joined("#obby");
        let changes = h.feed(":s PROP #obby +obsidianirc/censor +obsidianirc/history=30d");
        assert!(
            matches!(changes.as_slice(), [ModelChange::ChannelModesChanged { channel, named_modes, .. }, ModelChange::MessageAdded { .. }]
                if channel == "#obby" && named_modes.len() == 2)
        );
        let modes = &h.channel("#obby").named_modes;
        assert_eq!(modes.get("obsidianirc/censor"), Some(&None));
        assert_eq!(
            modes.get("obsidianirc/history"),
            Some(&Some("30d".to_string())),
            "a letter means nothing without the server saying what it does; the name is stable"
        );
    }

    #[test]
    fn removing_a_named_mode_ignores_the_parameter_it_carries() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s PROP #obby +obsidianirc/history=30d");
        h.feed(":s PROP #obby -obsidianirc/history=30d");
        assert!(
            !h.channel("#obby")
                .named_modes
                .contains_key("obsidianirc/history")
        );
    }

    #[test]
    fn a_prop_listing_reports_state_rather_than_a_change() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":s 961 me #obby obsidianirc/censor obsidianirc/history=7d");
        let modes = &h.channel("#obby").named_modes;
        assert_eq!(
            modes.len(),
            2,
            "a listing has no signs, so every entry is set"
        );
        assert_eq!(
            modes.get("obsidianirc/history"),
            Some(&Some("7d".to_string()))
        );
    }

    #[test]
    fn a_prop_for_a_channel_we_never_joined_invents_nothing() {
        let mut h = Harness::new();
        assert_eq!(
            h.feed(":s PROP #ghost +obsidianirc/censor"),
            [] as [ModelChange; 0]
        );
        assert_eq!(h.model.channels().count(), 0);
    }

    #[test]
    fn a_message_event_carries_the_message() {
        let mut h = Harness::new().joined("#obby");
        let changes = h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :hello");
        let [
            ModelChange::MessageAdded {
                target,
                message,
                send_id: None,
                unread: 1,
                mentions: 0,
            },
        ] = changes.as_slice()
        else {
            panic!("one message is one change, got {changes:?}");
        };
        assert_eq!(target, "#obby");
        assert_eq!(message.text, "hello");
        assert_eq!(Some(&**message), h.channel("#obby").log.get("m1"));
    }

    #[test]
    fn a_member_event_names_who_changed_and_what_they_hold() {
        let mut h = Harness::new().joined("#obby");
        let joined = h.feed(":bob!u@h JOIN #obby acct :Bob");
        assert!(
            matches!(joined.as_slice(), [ModelChange::MemberChanged { channel, member }, _]
                if channel == "#obby" && member.person.nick == "bob" && member.person.account.as_deref() == Some("acct"))
        );
        let opped = h.feed(":op!u@h MODE #obby +o bob");
        assert!(
            matches!(opped.as_slice(), [ModelChange::MemberChanged { member, .. }, ModelChange::MessageAdded { .. }] if member.prefixes == "@"),
            "a membership mode changes one member and no channel mode"
        );
        assert_eq!(
            h.feed(":bob!u@h PART #obby").first(),
            Some(&ModelChange::MemberLeft {
                channel: "#obby".to_string(),
                nick: "bob".to_string(),
            })
        );
    }

    #[test]
    fn a_member_list_is_reported_once_when_it_ends() {
        let mut h = Harness::new().joined("#obby");
        for line in [
            ":s 353 me = #obby :@alice bob",
            ":s 353 me = #obby :carol",
            ":s 352 me #obby ident host irc bob H :0 Bob",
            ":s 354 me 332 #obby ident host carol H acct :Carol",
        ] {
            assert_eq!(h.feed(line), [] as [ModelChange; 0]);
        }
        for end in [":s 366 me #obby :End", ":s 315 me #obby :End"] {
            assert_eq!(
                h.feed(end),
                [ModelChange::MembersReset {
                    channel: "#obby".to_string()
                }]
            );
        }
        assert_eq!(h.channel("#obby").members.len(), 4);
    }

    #[test]
    fn someone_we_only_talk_to_in_private_still_reports_going_away() {
        let mut h = Harness::new();
        h.feed(":bob!u@h PRIVMSG me :psst");
        let changes = h.feed(":bob!u@h AWAY :lunch");
        assert!(
            matches!(changes.as_slice(), [ModelChange::PersonChanged { person }] if person.away.as_deref() == Some("lunch"))
        );
    }

    #[test]
    fn an_edit_to_a_message_we_do_not_hold_still_reaches_the_host() {
        let mut h = Harness::new().joined("#obby");
        for (line, edit) in [
            (
                "@+draft/react=👍;+reply=old :carol!u@h TAGMSG #obby",
                MessageEdit::React {
                    by: "carol".to_string(),
                    emoji: "👍".to_string(),
                    username: Some("u".to_string()),
                    host: Some("h".to_string()),
                },
            ),
            (
                ":op!u@h REDACT #obby old",
                MessageEdit::Redact {
                    by: "op".to_string(),
                    reason: None,
                },
            ),
        ] {
            assert_eq!(
                h.feed(line),
                [ModelChange::MessageEdited {
                    target: "#obby".to_string(),
                    msgid: "old".to_string(),
                    edit,
                }]
            );
        }
        assert!(h.channel("#obby").log.is_empty());
    }

    #[test]
    fn a_reactor_is_one_person_however_their_nick_is_spelled() {
        let mut h = Harness::new().joined("#obby");
        h.feed("@msgid=m1 :bob!u@h PRIVMSG #obby :something");
        h.feed("@+draft/react=👍;+reply=m1 :[c]!u@h TAGMSG #obby");
        assert_eq!(
            h.feed("@+draft/react=👍;+reply=m1 :{C}!u@h TAGMSG #obby"),
            [] as [ModelChange; 0]
        );
        h.feed("@+draft/unreact=👍;+reply=m1 :{C}!u@h TAGMSG #obby");
        let message = h.channel("#obby").log.get("m1").expect("the message");
        assert!(message.reactions.is_empty());
    }

    #[test]
    fn a_notice_is_not_an_ordinary_message() {
        let mut h = Harness::new().joined("#obby");
        h.feed(":bob!u@h NOTICE #obby :careful");
        assert_eq!(
            h.channel("#obby").log.last().map(|m| m.kind.clone()),
            Some(MessageKind::Notice)
        );
    }
}
