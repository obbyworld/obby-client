//! The Obby vendored extensions.
//!
//! Implemented against the wire the running server and client speak, rather than against the
//! published <https://github.com/obbyworld/extensions>. The two disagree in
//! about twenty places: the repository names a batch type and an attribution tag for channel-bots
//! that do not exist on the wire, and describes a `manage-bots` permission that exists in neither
//! the server nor the client.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::{CaseFolded, Casemapping, MessageTag, RawMessage as Line};

use crate::json::{Json, Object, field_string};
use crate::secret::Secret;

/// A preview of a link someone posted, built by the server and attached to the message.
///
/// The server fetches the page; a client never does. There is no capability to negotiate, and the
/// server refuses these tags from any sender but itself, so a peer cannot forge one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct LinkPreview {
    /// The page title. Always present when a preview exists at all.
    pub title: String,
    /// A description of the page, when the page offered one.
    pub snippet: Option<String>,
    /// An image, already re-hosted by the server when it has a filehost configured.
    pub image: Option<String>,
}

impl LinkPreview {
    /// Read a preview off a TAGMSG, with the message it describes.
    ///
    /// The tags carry no capability and arrive on a bare TAGMSG whose `+reply` names the message
    /// being previewed. Both spellings of the reply tag are accepted, because the server sends one
    /// from its filehost module and the other from its bot module.
    pub fn parse(line: &Line) -> Option<(String, Self)> {
        let title = line.tag("obsidianirc/link-preview-title")?.to_string();
        let msgid = line
            .tag("+reply")
            .or_else(|| line.tag("+draft/reply"))?
            .to_string();
        Some((
            msgid,
            Self {
                title,
                snippet: line
                    .tag("obsidianirc/link-preview-snippet")
                    .map(ToString::to_string),
                image: line
                    .tag("obsidianirc/link-preview-meta")
                    .map(ToString::to_string),
            },
        ))
    }
}

/// The set of commands the server says we may currently use.
///
/// The server pushes this on connect and again whenever it changes, such as after an `OPER`. A
/// batch carries additions and removals together, so both are applied at once.
#[derive(Debug, Clone, Default)]
pub(crate) struct Commands {
    available: BTreeSet<String>,
}

impl Commands {
    /// Apply one `CMDSLIST` line's worth of `+name` and `-name` tokens.
    ///
    /// A long list is split across several lines inside one batch, so this is called per line and
    /// the effects accumulate.
    pub(crate) fn apply(&mut self, line: &Line) {
        for token in line
            .params
            .iter()
            .flat_map(|param| param.split_whitespace())
        {
            if let Some(name) = token.strip_prefix('+') {
                if self.available.len() < MAX_ALLOWED_COMMANDS {
                    self.available.insert(name.to_ascii_uppercase());
                }
            } else if let Some(name) = token.strip_prefix('-') {
                self.available.remove(&name.to_ascii_uppercase());
            }
        }
    }

    /// True when the server says we may use this command.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.available.contains(&name.to_ascii_uppercase())
    }

    /// Every command we may use, in name order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &str> {
        self.available.iter().map(String::as_str)
    }
}

/// What the server knows about a bot in a channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct Bot {
    /// The bot's nick.
    pub nick: String,
    /// The identifier the server gave it, for a bot in the server's own directory.
    pub id: Option<String>,
    /// True when it serves the whole network, and false when it serves its channels.
    pub network: bool,
    /// True when an operator configured this bot, rather than it registering itself.
    pub from_config: bool,
    /// Whether an operator lets it work, when the server says. Only operators hear of one that may
    /// not.
    pub status: Option<BotStatus>,
    /// True when it is there to answer, when the server says.
    pub online: Option<bool>,
    /// The name it shows beside its nick, when it has one and the server says.
    pub realname: Option<String>,
    /// The channels it is in, when the server says. It can name some that we are not in.
    pub channels: Option<Vec<String>>,
    /// How the server reaches it, when the server says.
    pub transport: Option<BotTransport>,
    /// What people type before its commands in clients that know nothing of bots, such as `!`.
    pub prefix: Option<String>,
    /// The commands it offers, without the ones in [`PRIVILEGED_COMMANDS`]. Nothing while we asked
    /// for them and have no answer yet, and empty when it has none.
    pub commands: Option<Vec<BotCommand>>,
}

/// Whether an operator lets a bot work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BotStatus {
    /// It works.
    Active,
    /// It waits for an operator to approve it.
    Pending,
    /// An operator stopped it.
    Suspended,
    /// An operator deleted it.
    Deleted,
}

/// What an operator does with a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BotChange {
    /// Let a bot that waits for it work.
    Approve,
    /// Stop it until an operator lets it work again.
    Suspend,
    /// Let it work again.
    Unsuspend,
    /// Take it off the server.
    Delete,
}

/// How a server reaches a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BotTransport {
    /// Over a connection that the bot keeps open.
    Gateway,
    /// Over an address that the server calls.
    Webhook,
    /// Over both.
    Both,
}

impl Bot {
    /// Which bot a name belongs to when several offer it: the lowest one.
    fn rank(&self) -> u8 {
        match (self.network, &self.id) {
            (true, _) => 0,
            (false, Some(_)) => 1,
            (false, None) => 2,
        }
    }
}

/// One command a bot offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct BotCommand {
    /// What to type, without its leading slash.
    pub name: String,
    /// What it does.
    pub description: Option<String>,
    /// True when it runs in a channel, where everybody sees it.
    pub public: bool,
    /// True when it runs in a channel, between us and the bot.
    pub private: bool,
    /// True when it runs in a private chat with the bot.
    pub pm: bool,
    /// What it asks for, in the order to ask for it.
    pub options: Vec<BotOption>,
}

/// One thing a bot command asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct BotOption {
    /// Its name.
    pub name: String,
    /// What it is.
    pub description: Option<String>,
    /// What it holds.
    pub kind: BotOptionKind,
    /// True when the command does not run without it.
    pub required: bool,
    /// The only values it takes, or empty when it takes any.
    pub choices: Vec<String>,
}

/// What an option of a bot command holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BotOptionKind {
    /// Any text, also for a kind we do not know.
    #[default]
    Text,
    /// A whole number.
    Integer,
    /// A number.
    Number,
    /// Yes or no, as `true`, `1`, `yes` or `on`, or `false`, `0`, `no` or `off`.
    Boolean,
    /// The nick of a person.
    User,
    /// The name of a channel.
    Channel,
    /// A password. Hide it while the user types, and keep it out of what you store.
    Password,
}

/// What is wrong with an option of a bot command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum BotOptionProblem {
    /// The command needs it.
    Missing,
    /// The command has no such option.
    Unknown,
    /// It has to be a whole number.
    NotInteger,
    /// It has to be a number.
    NotNumber,
    /// It has to be yes or no.
    NotBoolean,
    /// It has to be one of the choices.
    NotAChoice,
}

impl BotOption {
    fn decode(value: &Json) -> Option<Self> {
        let is_set = |name| value.field(name) == Some(&Json::Bool(true));
        let kind = match value.field("type").and_then(Json::as_str) {
            _ if is_set("password") => BotOptionKind::Password,
            Some("password") => BotOptionKind::Password,
            Some("int") => BotOptionKind::Integer,
            Some("number") => BotOptionKind::Number,
            Some("bool") => BotOptionKind::Boolean,
            Some("user") => BotOptionKind::User,
            Some("channel") => BotOptionKind::Channel,
            _ => BotOptionKind::Text,
        };
        Some(Self {
            name: field_string(value, "name")?,
            description: field_string(value, "description"),
            kind,
            required: is_set("required"),
            choices: texts(value, "choices"),
        })
    }

    /// Add what the user typed for this option to the ones we send.
    fn write(&self, typed: &str, to: Object) -> Result<Object, BotOptionProblem> {
        if !self.choices.is_empty() {
            let is_it = |choice: &&String| choice.to_lowercase() == typed.to_lowercase();
            let choice = self.choices.iter().find(is_it);
            return choice
                .map(|choice| to.text(&self.name, choice))
                .ok_or(BotOptionProblem::NotAChoice);
        }
        match self.kind {
            BotOptionKind::Integer => typed
                .parse::<i64>()
                .map(|number| to.plain(&self.name, &number))
                .map_err(|_| BotOptionProblem::NotInteger),
            BotOptionKind::Number => typed
                .parse()
                .ok()
                .filter(|number: &f64| number.is_finite())
                .map(|number| to.plain(&self.name, &number))
                .ok_or(BotOptionProblem::NotNumber),
            BotOptionKind::Boolean => match typed.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Ok(to.plain(&self.name, &true)),
                "false" | "0" | "no" | "off" => Ok(to.plain(&self.name, &false)),
                _ => Err(BotOptionProblem::NotBoolean),
            },
            BotOptionKind::Text
            | BotOptionKind::User
            | BotOptionKind::Channel
            | BotOptionKind::Password => Ok(to.text(&self.name, typed)),
        }
    }
}

/// True for a name the user can type as one word. Around any other the user would send what the bot
/// wrote there, and `/quit` or `:x` reads as something else.
fn is_one_word(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['/', ':'])
        && !name.contains(|c: char| c == '@' || c.is_whitespace() || is_invisible(c))
}

impl BotCommand {
    fn decode(value: &Json) -> Option<Self> {
        let contexts = texts(value, "contexts");
        let has = |name: &str| contexts.iter().any(|context| context == name);
        let (mut public, mut private, mut pm) = (has("public"), has("private"), has("pm"));
        if !(public || private || pm) {
            // older bots say who sees it and where it runs in two fields
            let scopes = texts(value, "scopes");
            pm = scopes.iter().any(|scope| scope == "dm");
            let in_channel = !pm || scopes.iter().any(|scope| scope == "channel");
            let is_private = value.field("visibility").and_then(Json::as_str) == Some("private");
            (public, private) = (in_channel && !is_private, in_channel && is_private);
        }
        let options = value.field("options").and_then(Json::as_array);
        Some(Self {
            name: field_string(value, "name")
                .filter(|name| is_one_word(name) && !is_privileged(name))?,
            description: field_string(value, "description"),
            public,
            private,
            pm,
            options: options
                .unwrap_or_default()
                .iter()
                .filter_map(BotOption::decode)
                .collect(),
        })
    }

    /// What the user typed as the JSON the bot reads, or the option that is wrong.
    pub(crate) fn write_options(
        &self,
        typed: &BTreeMap<String, Secret>,
    ) -> Result<Object, (String, BotOptionProblem)> {
        let is_known = |name: &&String| self.options.iter().any(|option| option.name == **name);
        if let Some(name) = typed.keys().find(|name| !is_known(name)) {
            return Err((name.clone(), BotOptionProblem::Unknown));
        }
        let mut written = Object::new();
        for option in &self.options {
            let value = typed.get(&option.name).map_or("", Secret::expose).trim();
            if !value.is_empty() {
                written = option
                    .write(value, written)
                    .map_err(|problem| (option.name.clone(), problem))?;
            } else if option.required {
                return Err((option.name.clone(), BotOptionProblem::Missing));
            }
        }
        Ok(written)
    }

    pub(crate) fn takes_password(&self, name: &str) -> bool {
        self.options
            .iter()
            .any(|option| option.name == name && option.kind == BotOptionKind::Password)
    }
}

/// True for a character that changes what a name is without showing.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    ) || c.is_control()
}

/// The text in a field without what changes it and does not show, when any is left.
fn visible_text(value: &Json, field: &str) -> Option<String> {
    let text = value.field(field).and_then(Json::as_str)?;
    let text: String = text.chars().filter(|c| !is_invisible(*c)).collect();
    (!text.is_empty()).then_some(text)
}

/// The texts in an array field.
fn texts(value: &Json, field: &str) -> Vec<String> {
    let items = value.field(field).and_then(Json::as_array);
    let texts = items.unwrap_or_default().iter().filter_map(Json::as_text);
    texts.collect()
}

/// The bot command a message answers, as whoever sent the message tells it.
///
/// Nobody verifies it. The server passes it on unread, so a bot can name a person who never ran
/// the command. Say so where you show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
pub struct BotInvocation {
    /// Who ran the command, by the word of the sender alone.
    pub nick: String,
    /// The command, without its leading slash.
    pub command: String,
    /// What they gave with it, by the name of each option. A number and a yes or no are text here.
    /// We leave out what the bot told us is a password.
    pub options: BTreeMap<String, String>,
}

impl BotInvocation {
    /// Read the base64 JSON a `+draft/invoked-by` tag carries.
    pub(crate) fn decode(payload: &str) -> Option<Self> {
        let value = decode_tag_json(payload)?;
        let options = match value.field("options") {
            Some(Json::Object(options)) => options.as_slice(),
            _ => &[],
        };
        Some(Self {
            nick: field_string(&value, "nick")?,
            command: field_string(&value, "name")?,
            options: options
                .iter()
                .take(MAX_INVOCATION_OPTIONS)
                .filter_map(|(name, value)| Some((name.clone(), value.as_text()?)))
                .collect(),
        })
    }
}

/// Command names that never go to a bot.
///
/// People type a password after some of these, and the others belong to the server, its operators
/// and its services. A bot that offers one could collect what they type.
pub const PRIVILEGED_COMMANDS: &[&str] = &[
    "oper",
    "deoper",
    "ns",
    "nickserv",
    "cs",
    "chanserv",
    "ms",
    "memoserv",
    "os",
    "operserv",
    "bs",
    "botserv",
    "hs",
    "hostserv",
    "identify",
    "register",
    "ghost",
    "recover",
    "regain",
    "release",
    "sajoin",
    "sapart",
    "sanick",
    "samode",
    "saquit",
    "kill",
    "kline",
    "gline",
    "zline",
    "shun",
    "kick",
    "mode",
    "ban",
    "unban",
    "akick",
    "akill",
    "restart",
    "rehash",
    "die",
    "msg",
    "query",
    "sendpass",
    "setpass",
    "resetpass",
    "login",
    "logout",
    "auth",
    "pass",
    "password",
    "server",
    "connect",
    "squit",
    "certfp",
    "tls",
    "sasl",
];

/// How many bots we keep, how many commands of each, and how large a payload we decode. What comes
/// after the limit is dropped.
const MAX_BOTS: usize = 256;
const MAX_BOT_COMMANDS: usize = 256;
const MAX_BOT_PAYLOAD_BYTES: usize = 32 * 1024;

/// How many options of one invocation we keep.
const MAX_INVOCATION_OPTIONS: usize = 64;

/// How many allowed commands we keep.
const MAX_ALLOWED_COMMANDS: usize = 1024;

/// The tag an announcement of a bot rides on, on a bodiless `TAGMSG`.
///
/// The published extensions repository names the batch `obby.world/bot-list` and puts the payload
/// under `draft/bot-cmds`; the wire uses the capability name as the batch type and this tag.
pub(crate) const BOT_INFO_TAG: &str = "obby.world/bot-info";

/// The tag a bot answers a command-list query with, on a bodiless `TAGMSG`.
pub(crate) const BOT_COMMANDS_TAG: &str = "+draft/bot-cmds";

/// The batch a list of commands too long for one tag comes in, a piece on each line.
pub(crate) const BOT_COMMANDS_BATCH: &str = "draft/bot-cmds";

/// The tag a bot says with that its commands changed.
pub(crate) const BOT_COMMANDS_CHANGED_TAG: &str = "+draft/bot-cmds-changed";

/// The tag that asks a bot for its commands.
pub(crate) const BOT_QUERY_TAG: &str = "+draft/bot-cmds-query";

/// The tag that runs a command.
pub(crate) const BOT_COMMAND_TAG: &str = "+draft/bot-cmd";

/// The tag a bot puts on its reply, to say which command it answers.
pub(crate) const INVOKED_BY_TAG: &str = "+draft/invoked-by";

/// True for a service URL the server may point us at: https with no credentials in it, or http on
/// this machine so a local stack can serve one.
pub(crate) fn is_safe_service_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || url.contains(|c: char| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map_or("", |(host, _)| host),
        None => authority.split(':').next().unwrap_or_default(),
    };
    if host.is_empty() {
        return false;
    }
    scheme.eq_ignore_ascii_case("https")
        || (scheme.eq_ignore_ascii_case("http") && is_loopback(host))
}

fn is_loopback(host: &str) -> bool {
    let is_octet = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host
            .strip_prefix("127.")
            .is_some_and(|rest| rest.split('.').count() == 3 && rest.split('.').all(is_octet))
}

/// One announcement the server made about a bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BotInfo {
    /// True when the server is withdrawing the bot.
    pub removed: bool,
    /// The bot.
    pub bot: Bot,
}

impl BotInfo {
    /// Read the base64 JSON an `obby.world/bot-info` tag carries.
    pub(crate) fn decode(payload: &str) -> Option<Self> {
        let value = decode_tag_json(payload)?;
        let nick = field_string(&value, "nick")?;
        let word = |name| value.field(name).and_then(Json::as_str);
        Some(Self {
            removed: field_string(&value, "event").as_deref() == Some("remove"),
            bot: Bot {
                nick,
                id: field_string(&value, "bot_id"),
                network: field_string(&value, "scope").as_deref() == Some("server"),
                from_config: value.field("from_config") == Some(&Json::Bool(true)),
                status: match word("status") {
                    Some("active") => Some(BotStatus::Active),
                    Some("pending") => Some(BotStatus::Pending),
                    Some("suspended") => Some(BotStatus::Suspended),
                    Some("deleted") => Some(BotStatus::Deleted),
                    _ => None,
                },
                online: match value.field("online") {
                    Some(Json::Bool(online)) => Some(*online),
                    _ => None,
                },
                realname: visible_text(&value, "realname"),
                channels: value.field("channels").map(|_| texts(&value, "channels")),
                transport: match word("transport") {
                    Some("gateway") => Some(BotTransport::Gateway),
                    Some("webhook") => Some(BotTransport::Webhook),
                    Some("both") => Some(BotTransport::Both),
                    _ => None,
                },
                prefix: visible_text(&value, "prefix"),
                commands: value.field("commands").map(|_| bot_commands(&value)),
            },
        })
    }
}

/// Read the base64 JSON a `+draft/bot-cmds` tag carries.
///
/// The payload is `{prefix?, commands}`.
pub(crate) fn decode_bot_commands(payload: &str) -> Option<(Option<String>, Vec<BotCommand>)> {
    let value = decode_tag_json(payload)?;
    Some((visible_text(&value, "prefix"), bot_commands(&value)))
}

/// Put a list of commands that came in pieces back into one line.
pub(crate) fn joined_commands(pieces: Vec<Line>) -> Vec<Line> {
    let mut pieces = pieces.into_iter();
    let Some(mut first) = pieces.next() else {
        return Vec::new();
    };
    let mut payload = first.tag(BOT_COMMANDS_TAG).unwrap_or_default().to_string();
    for piece in pieces.filter(|piece| piece.source == first.source) {
        payload.push_str(piece.tag(BOT_COMMANDS_TAG).unwrap_or_default());
    }
    first.tags.set(MessageTag::new(BOT_COMMANDS_TAG, payload));
    alloc::vec![first]
}

fn decode_tag_json(payload: &str) -> Option<Json> {
    use base64::Engine as _;
    if payload.len() > MAX_BOT_PAYLOAD_BYTES {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    Json::parse(core::str::from_utf8(&bytes).ok()?)
}

/// The `commands` array of a bot payload, skipping any entry whose name is not one word to type
/// or never goes to a bot.
fn bot_commands(value: &Json) -> Vec<BotCommand> {
    value
        .field("commands")
        .and_then(Json::as_array)
        .unwrap_or_default()
        .iter()
        .take(MAX_BOT_COMMANDS)
        .filter_map(BotCommand::decode)
        .collect()
}

/// A bot we know about.
#[derive(Debug, Clone, Default)]
pub(crate) struct KnownBot {
    pub bot: Bot,
    /// Its channels, folded once because we look for ours in them often.
    pub channels: BTreeSet<CaseFolded>,
    /// True when the host sees it.
    pub is_shown: bool,
}

impl KnownBot {
    pub(crate) fn new(bot: Bot, casemapping: Casemapping) -> Self {
        let channels = bot.channels.iter().flatten();
        Self {
            channels: channels.map(|name| casemapping.fold(name)).collect(),
            bot,
            is_shown: false,
        }
    }

    /// Note that it joined a channel. False when that is no news, or the server does not say where
    /// it is.
    pub(crate) fn join(&mut self, key: CaseFolded, name: &str) -> bool {
        let Some(names) = &mut self.bot.channels else {
            return false;
        };
        let is_new = self.channels.insert(key);
        names.extend(is_new.then(|| name.to_string()));
        is_new
    }

    /// Note that it left a channel. False when that is no news.
    pub(crate) fn leave(&mut self, key: &CaseFolded, casemapping: Casemapping) -> bool {
        let was_in = self.channels.remove(key);
        if let Some(names) = self.bot.channels.as_mut().filter(|_| was_in) {
            names.retain(|name| casemapping.fold(name) != *key);
        }
        was_in
    }

    /// Note that it left the server. False when it was in no channel.
    pub(crate) fn quit(&mut self) -> bool {
        self.bot.channels.iter_mut().for_each(Vec::clear);
        !core::mem::take(&mut self.channels).is_empty()
    }
}

/// The bots we know about, keyed by their folded nick.
#[derive(Debug, Clone, Default)]
pub(crate) struct Bots {
    known: BTreeMap<String, KnownBot>,
}

impl Bots {
    /// Record a bot. When we hold too many, one that the host does not see makes room. Without such
    /// a one there is no room, and it returns false.
    pub(crate) fn insert(&mut self, key: String, bot: KnownBot) -> bool {
        if self.known.len() >= MAX_BOTS && !self.known.contains_key(&key) {
            let hidden = self.known.iter().find(|(_, bot)| !bot.is_shown);
            let Some(hidden) = hidden.map(|(key, _)| key.clone()) else {
                return false;
            };
            self.known.remove(&hidden);
        }
        self.known.insert(key, bot);
        true
    }

    /// Forget a bot.
    pub(crate) fn remove(&mut self, key: &str) -> Option<KnownBot> {
        self.known.remove(key)
    }

    /// Forget every bot.
    ///
    /// Which bots exist is a live view: a server replays what it knows on connect and says nothing
    /// about one that was removed while we were away.
    pub(crate) fn forget(&mut self) {
        self.known.clear();
    }

    /// File every bot and its channels again under the casemapping the server just stated.
    pub(crate) fn refold(&mut self, casemapping: Casemapping) {
        let known = core::mem::take(&mut self.known).into_values();
        self.known = known
            .map(|KnownBot { bot, is_shown, .. }| {
                let key = casemapping.fold(&bot.nick).into_string();
                let refolded = KnownBot::new(bot, casemapping);
                (
                    key,
                    KnownBot {
                        is_shown,
                        ..refolded
                    },
                )
            })
            .collect();
    }

    /// The folded nick of every bot.
    pub(crate) fn keys(&self) -> Vec<String> {
        self.known.keys().cloned().collect()
    }

    /// A bot we know about.
    pub(crate) fn get(&self, key: &str) -> Option<&KnownBot> {
        self.known.get(key)
    }

    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut KnownBot> {
        self.known.get_mut(key)
    }

    /// Every bot, in the order in which they get a command that several of them offer.
    pub(crate) fn by_rank(&self) -> Vec<&KnownBot> {
        let mut bots: Vec<&KnownBot> = self.known.values().collect();
        bots.sort_by_key(|known| known.bot.rank());
        bots
    }

    /// Keep what we know about a bot under its new nick. False when we do not know it.
    pub(crate) fn rename(&mut self, from: &str, to: String, nick: &str) -> bool {
        let Some(mut known) = self.known.remove(from) else {
            return false;
        };
        known.bot.nick = nick.to_string();
        self.known.insert(to, known);
        true
    }

    /// Take the passwords out of what a bot says it was asked.
    pub(crate) fn hide_passwords(&self, key: &str, invoked: &mut BotInvocation) {
        let commands = self
            .known
            .get(key)
            .and_then(|known| known.bot.commands.as_ref());
        let command = commands
            .into_iter()
            .flatten()
            .find(|command| command.name.eq_ignore_ascii_case(&invoked.command));
        if let Some(command) = command {
            let options = &mut invoked.options;
            options.retain(|name, _| !command.takes_password(name));
        }
    }
}

/// True when this command name never goes to a bot.
pub fn is_privileged(name: &str) -> bool {
    PRIVILEGED_COMMANDS
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(raw: &str) -> Line {
        Line::parse(raw).expect("the test line should parse")
    }

    #[test]
    fn a_service_url_is_https_or_local_http() {
        for safe in [
            "https://files.example.org/upload",
            "HTTPS://files.example.org:8443",
            "http://localhost:8080/upload",
            "http://127.0.0.1/upload",
            "http://[::1]:3000",
        ] {
            assert!(is_safe_service_url(safe), "{safe}");
        }
        for unsafe_url in [
            "http://files.example.org/upload",
            "ftp://files.example.org",
            "javascript:alert(1)",
            "https://user:pass@files.example.org",
            "https://@files.example.org",
            "https://",
            "http://127.0.0.1.evil.example",
            "http://localhost.evil.example",
            "https://files.example.org/\u{7}",
            "https://files.example.org/a b",
            "files.example.org",
        ] {
            assert!(!is_safe_service_url(unsafe_url), "{unsafe_url}");
        }
    }

    #[test]
    fn a_preview_names_the_message_it_describes() {
        let (msgid, preview) = LinkPreview::parse(&line(
            "@+reply=m1;obsidianirc/link-preview-title=Example;obsidianirc/link-preview-snippet=A\\spage;obsidianirc/link-preview-meta=https://h/i.png :s TAGMSG #obby",
        ))
        .expect("a preview");
        assert_eq!(msgid, "m1");
        assert_eq!(preview.title, "Example");
        assert_eq!(preview.snippet.as_deref(), Some("A page"));
        assert_eq!(preview.image.as_deref(), Some("https://h/i.png"));
    }

    #[test]
    fn a_preview_needs_only_a_title() {
        let (_, preview) = LinkPreview::parse(&line(
            "@+draft/reply=m1;obsidianirc/link-preview-title=Bare :s TAGMSG #obby",
        ))
        .expect("a preview");
        assert_eq!(preview.snippet, None);
        assert_eq!(preview.image, None);
    }

    #[test]
    fn a_preview_with_nothing_to_attach_to_is_not_one() {
        assert!(
            LinkPreview::parse(&line(
                "@obsidianirc/link-preview-title=Orphan :s TAGMSG #obby"
            ))
            .is_none(),
            "without a reply tag there is no message to hang it on"
        );
        assert!(LinkPreview::parse(&line("@+reply=m1 :s TAGMSG #obby")).is_none());
    }

    #[test]
    fn the_command_list_adds_and_removes_in_one_pass() {
        let mut commands = Commands::default();
        commands.apply(&line(":s CMDSLIST +JOIN +PART +OPER"));
        assert!(
            commands.contains("join"),
            "command names are case-insensitive"
        );

        commands.apply(&line(":s CMDSLIST -OPER +TOPIC"));
        let left: Vec<&str> = commands.iter().collect();
        assert_eq!(left, ["JOIN", "PART", "TOPIC"]);
    }

    #[test]
    fn a_command_list_split_across_lines_accumulates() {
        let mut commands = Commands::default();
        commands.apply(&line(":s CMDSLIST +JOIN +PART"));
        commands.apply(&line(":s CMDSLIST +TOPIC"));
        assert_eq!(
            commands.iter().count(),
            3,
            "a long list arrives as several lines in one batch"
        );
    }

    fn base64(text: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    #[test]
    fn a_bot_announcement_reads_back() {
        let info = BotInfo::decode(&base64(
            r#"{"event":"add","bot_id":"b1","nick":"weatherbot","from_config":true,"commands":[{"name":"forecast","description":"the weather"},{"name":"nodesc"}]}"#,
        ))
        .expect("an announcement");
        assert!(!info.removed);
        assert_eq!(info.bot.nick, "weatherbot");
        assert_eq!(info.bot.id.as_deref(), Some("b1"));
        assert!(info.bot.from_config);
        let commands = info.bot.commands.expect("its commands");
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].description.as_deref(), Some("the weather"));
        assert_eq!(commands[1].description, None);
    }

    #[test]
    fn a_withdrawal_says_so() {
        let info = BotInfo::decode(&base64(r#"{"event":"remove","nick":"weatherbot"}"#))
            .expect("an announcement");
        assert!(info.removed);
        assert!(
            !info.bot.from_config,
            "a bot must opt in to the trusted set"
        );
    }

    #[test]
    fn an_announcement_with_no_nick_is_not_one() {
        assert!(BotInfo::decode(&base64(r#"{"event":"add","bot_id":"b1"}"#)).is_none());
        assert!(BotInfo::decode("not base64 at all $$$").is_none());
        assert!(BotInfo::decode(&base64("{not json")).is_none());
    }

    #[test]
    fn a_command_list_arrives_on_its_own_line() {
        let (prefix, commands) = decode_bot_commands(&base64(
            r#"{"prefix":"/","commands":[{"name":"forecast"}]}"#,
        ))
        .expect("a command list");
        assert_eq!(prefix.as_deref(), Some("/"));
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "forecast");
    }

    #[test]
    fn privileged_names_are_matched_regardless_of_case() {
        assert!(is_privileged("OPER"));
        assert!(is_privileged("NickServ"));
        assert!(!is_privileged("weather"));
    }
}
