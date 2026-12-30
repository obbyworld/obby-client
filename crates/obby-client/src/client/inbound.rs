//! What a registered connection hears: batches, tag-only messages, presence and standard replies.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use obby_proto::Message;

use super::{Client, Event, Severity};
use crate::batch::ClosedBatch;
use crate::label::DEFAULT_TIMEOUT_MS;
use crate::monitor;
use crate::session::{self, Change};
use crate::timer::{Deadline, TYPING_EXPIRY_MS};

/// The batch type that carries replayed history.
const CHATHISTORY_BATCH: &str = "chathistory";

/// The batch type that wraps one message a server split across several lines.
const MULTILINE_BATCH: &str = "draft/multiline";

/// The tag on a line that continues the previous one with no line break between them.
const MULTILINE_CONCAT: &str = "draft/multiline-concat";

impl Client {
    pub(super) fn handle_batch(&mut self, message: &Message) {
        let reference = message.param(0).unwrap_or_default();
        if reference.starts_with('+') {
            self.batches.open(message);
            return;
        }
        let Some(closed) = self.batches.close(message) else {
            return;
        };
        self.drain_batch(closed);
    }

    fn drain_batch(&mut self, closed: ClosedBatch) {
        // an inner batch closes while its parent is still open, so the ancestor chain is what says
        // whether these lines are replayed history
        let historical = closed.kind == CHATHISTORY_BATCH
            || closed
                .parent
                .as_deref()
                .is_some_and(|parent| self.batches.is_within(parent, CHATHISTORY_BATCH));
        let closed = if closed.kind == MULTILINE_BATCH {
            join_multiline(closed)
        } else {
            closed
        };
        for message in closed.messages {
            self.fold(&message, historical);
        }
    }

    /// Fold one line into the model and surface whatever it changed.
    pub(super) fn fold(&mut self, message: &Message, historical: bool) {
        #[cfg(feature = "voice")]
        if !historical {
            self.watch_call(message);
        }
        let changes = {
            let mut ctx = session::Context {
                model: &mut self.model,
                isupport: &self.isupport,
                latest_ms: &mut self.latest_ms,
                historical,
            };
            session::apply(&mut ctx, message)
        };
        if changes.is_empty() {
            if session::accumulates(&message.command.to_ascii_uppercase()) {
                return;
            }
            self.events.push_back(Event::RawLine {
                message: message.clone(),
            });
            return;
        }
        for change in &changes {
            // NAMES gives us nicks and prefixes and nothing else, so joining is when we go and ask
            // who these people actually are
            if let Change::ChannelJoined { channel } = change {
                self.pending_joins.finish(&self.isupport.fold(channel));
                self.request_who(channel);
            }
            // the key is filed under the folded name the channel no longer has, and a reconnect needs
            // it to get back in
            if let Change::ChannelRenamed { from, to } = change {
                let (from, to) = (self.isupport.fold(from), self.isupport.fold(to));
                if let Some(key) = self.channel_keys.remove(&from) {
                    self.channel_keys.insert(to, key);
                }
            }
        }
        for change in changes {
            self.events.push_back(Event::ModelChanged { change });
        }
    }

    /// Ask who is in a channel, in the richest form the server supports.
    ///
    /// WHOX carries the account, which a plain WHO does not, and the account is what tells a client
    /// that two nicks are the same person.
    fn request_who(&mut self, channel: &str) {
        if self.isupport.has("WHOX") {
            self.send_line(&Message::new(
                "WHO",
                [
                    channel.to_string(),
                    alloc::format!("{},{}", session::WHOX_FIELDS, session::WHOX_TOKEN),
                ],
            ));
        } else {
            self.send_line(&Message::new("WHO", [channel]));
        }
    }

    /// Apply a channel-bots announcement or a bot's command list, if the line carries one.
    ///
    /// Both ride on a bodiless TAGMSG, batched on connect and unbatched afterwards, and neither is
    /// a message: filing one as one would put an empty row in a conversation.
    #[cfg(feature = "obby")]
    pub(super) fn handle_bot_tags(&mut self, message: &Message) -> bool {
        use crate::extensions::{BOT_COMMANDS_TAG, BOT_INFO_TAG, BotInfo, decode_bot_commands};

        if let Some(payload) = message.tag(BOT_INFO_TAG) {
            let Some(info) = BotInfo::decode(payload) else {
                self.dropped_lines = self.dropped_lines.saturating_add(1);
                return true;
            };
            let nick = info.bot.nick.clone();
            let key = self.isupport.fold(&nick).into_string();
            if info.removed {
                self.bots.remove(&key);
            } else {
                self.bots.insert(key.clone(), info.bot);
                // the announcement's own list goes through the same gate a bot's does, so a
                // self-registered bot cannot claim a privileged name by either route
                self.bots.set_commands(&key, info.commands);
            }
            self.events.push_back(Event::BotsChanged { nick });
            return true;
        }

        let Some(payload) = message.tag(BOT_COMMANDS_TAG) else {
            return false;
        };
        let (Some(commands), Some(source)) = (
            decode_bot_commands(payload),
            message.source.as_ref().map(|source| source.name.clone()),
        ) else {
            self.dropped_lines = self.dropped_lines.saturating_add(1);
            return true;
        };
        // a list from a nick the server never announced as a bot is refused: accepting one would
        // let anybody put entries in the command menu
        if self
            .bots
            .set_commands(self.isupport.fold(&source).as_str(), commands)
        {
            self.events.push_back(Event::BotsChanged { nick: source });
        }
        true
    }

    /// Surface a minted bearer token, from `TOKEN GENERATE <service> <endpoint> <token>`.
    ///
    /// Returns false for any other shape, so it still reaches the host raw.
    #[cfg(feature = "obby")]
    pub(super) fn handle_token(&mut self, message: &Message) -> bool {
        if message.param(0).is_none_or(|sub| sub != "GENERATE") {
            return false;
        }
        let (Some(service), Some(endpoint), Some(token)) =
            (message.param(1), message.param(2), message.param(3))
        else {
            return false;
        };
        self.events.push_back(Event::AuthToken {
            service: service.to_string(),
            endpoint: crate::extensions::is_safe_service_url(endpoint)
                .then(|| endpoint.to_string()),
            token: token.to_string(),
        });
        true
    }

    /// Apply a `+typing` tag, if the line carries one.
    ///
    /// A typing indicator is not a message and must not appear as one. It also expires on its own,
    /// because the `done` that would clear it can be lost, and a client that waits for it shows
    /// someone typing forever.
    pub(super) fn handle_typing(&mut self, message: &Message) -> bool {
        let Some(state) = message.tag("+typing") else {
            return false;
        };
        let (Some(target), Some(source)) = (message.param(0), message.source.as_ref()) else {
            return false;
        };
        let who = source.name.clone();
        // a message to us belongs to the conversation with the sender, not to one named after us
        let target = if self.isupport.is_channel(target) {
            target.to_string()
        } else {
            who.clone()
        };
        let folded_target = self.isupport.fold(&target);
        let folded_who = self.isupport.fold(&who);
        let typing = state == "active";

        let deadline = Deadline::Typing(
            folded_target.as_str().to_string(),
            folded_who.as_str().to_string(),
        );
        if typing {
            self.timers
                .set(deadline, self.monotonic_ms.saturating_add(TYPING_EXPIRY_MS));
        } else {
            self.timers.clear(&deadline);
        }

        if self.model.set_typing(&folded_target, folded_who, typing) {
            self.events.push_back(Event::TypingChanged {
                target,
                nick: who,
                active: typing,
            });
        }
        true
    }

    /// Stop showing someone as typing once their indicator has gone stale.
    pub(super) fn expire_typing(&mut self, target: &str, who: &str) {
        let (target, who) = (
            obby_proto::CaseFolded::already_folded(target),
            obby_proto::CaseFolded::already_folded(who),
        );
        if self.model.set_typing(&target, who.clone(), false) {
            self.events.push_back(Event::TypingChanged {
                target: target.into_string(),
                nick: who.into_string(),
                active: false,
            });
        }
    }

    /// Apply `730` (online) and `731` (offline), each carrying a comma-separated target list.
    pub(super) fn handle_monitor(&mut self, message: &Message) {
        let online = message.is("730");
        let Some(list) = message.param(1) else { return };
        for target in monitor::split_targets(list) {
            // the list carries full masks, and only the nick identifies the person
            let nick = target.split('!').next().unwrap_or(&target).to_string();
            let folded = self.isupport.fold(&nick);
            if online {
                self.monitor.mark_online(folded);
            } else {
                self.monitor.mark_offline(&folded);
            }
            self.events
                .push_back(Event::PresenceChanged { nick, online });
        }
    }

    /// Surface a `FAIL`, `WARN` or `NOTE`.
    ///
    /// The shape is `<command> <code> [context...] :<description>`, where the description is always
    /// last and everything between the code and it is context whose meaning depends on the code.
    /// Returns false when the line does not have the shape, so the caller still surfaces it raw.
    pub(super) fn handle_standard_reply(&mut self, severity: Severity, message: &Message) -> bool {
        let command = message.param(0).unwrap_or("*").to_string();
        let Some(code) = message.param(1).map(ToString::to_string) else {
            return false;
        };
        let text = message.trailing().unwrap_or_default().to_string();
        let context: Vec<String> = message
            .params
            .iter()
            .skip(2)
            .take(message.params.len().saturating_sub(3))
            .cloned()
            .collect();
        self.events.push_back(Event::ServerReply {
            severity,
            command,
            code,
            context,
            text,
        });
        true
    }
}

/// Put a message a server split across several lines back together.
///
/// The lines arrive as separate `PRIVMSG`s inside a `draft/multiline` batch, and a host that
/// treated them as separate messages would show one paragraph as several. A line tagged
/// `draft/multiline-concat` continues the one before it with nothing between them; every other
/// line starts a new line of the same message.
fn join_multiline(closed: ClosedBatch) -> ClosedBatch {
    let mut joined: Vec<Message> = Vec::new();
    for message in closed.messages {
        // the tag carries no value, so its presence is the whole signal
        let continues = message.tags.contains(MULTILINE_CONCAT);
        let is_text = message.is("PRIVMSG") || message.is("NOTICE");
        let Some(previous) = joined.last_mut() else {
            joined.push(message);
            continue;
        };
        // a line of another kind inside the batch is not part of the text, so it stays whole
        if !is_text || !previous.is(&message.command) || previous.param(0) != message.param(0) {
            joined.push(message);
            continue;
        }
        let separator = if continues { "" } else { "\n" };
        let addition = alloc::string::String::from(message.param(1).unwrap_or_default());
        if let Some(text) = previous.params.get_mut(1) {
            text.push_str(separator);
            text.push_str(&addition);
        }
    }
    ClosedBatch {
        messages: joined,
        ..closed
    }
}

/// JOINs we sent and have not heard the outcome of, each held until a deadline so a JOIN the
/// server never answers stops holding the next one back.
#[derive(Debug, Default)]
pub(super) struct PendingJoins(alloc::collections::BTreeMap<obby_proto::CaseFolded, u64>);

impl PendingJoins {
    pub(super) fn start(&mut self, channel: obby_proto::CaseFolded, now_ms: u64) {
        self.0
            .insert(channel, now_ms.saturating_add(DEFAULT_TIMEOUT_MS));
    }

    pub(super) fn is_pending(&self, channel: &obby_proto::CaseFolded) -> bool {
        self.0.contains_key(channel)
    }

    pub(super) fn finish(&mut self, channel: &obby_proto::CaseFolded) {
        self.0.remove(channel);
    }

    pub(super) fn expire(&mut self, now_ms: u64) {
        crate::timer::drain_due(&mut self.0, now_ms, |at| *at);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

/// The channel a server refused us, when this line is a refusal of a JOIN.
pub(super) fn refused_join(message: &Message) -> Option<&str> {
    const REFUSALS: [&str; 13] = [
        "403", "405", "470", "471", "473", "474", "475", "476", "477", "479", "489", "500", "520",
    ];
    if message.is("FAIL") && message.param(0) == Some("JOIN") {
        return message.param(2);
    }
    REFUSALS
        .contains(&message.command.as_str())
        .then(|| message.param(1))
        .flatten()
}
