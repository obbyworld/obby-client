//! The bots around us: who they are, what they offer, and running it.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::{CaseFolded, MAX_CLIENT_TAG_BYTES, MessageTag, RawMessage};

use super::checks::is_name;
use super::pacing::Lane;
use super::{Client, Event, Refusal};
use crate::extensions::{
    BOT_COMMAND_TAG, BOT_COMMANDS_CHANGED_TAG, BOT_COMMANDS_TAG, BOT_INFO_TAG, BOT_QUERY_TAG, Bot,
    BotCommand, BotInfo, BotStatus, KnownBot, decode_bot_commands,
};
use crate::secret::Secret;
use crate::session::{self, ModelChange};

impl Client {
    /// Apply a channel-bots announcement or what a bot says about its commands, if the line carries
    /// one.
    ///
    /// All of them ride on a bodiless TAGMSG, and none is a message: filing one as one would put an
    /// empty row in a conversation.
    pub(super) fn handle_bot_tags(&mut self, message: &RawMessage) -> bool {
        if let Some(payload) = message.tag(BOT_INFO_TAG) {
            // only the server announces bots, and a person's line always carries their username
            let source = message.source.as_ref();
            if source.is_none_or(|source| source.user.is_none()) {
                self.apply_announcement(payload);
            }
            return true;
        }
        let payload = message.tag(BOT_COMMANDS_TAG);
        if payload.is_none() && !message.tags.contains(BOT_COMMANDS_CHANGED_TAG) {
            return false;
        }
        // anybody can send these tags, so we look at who sent it before we decode what it holds
        let Some(nick) = self.bot_behind(message) else {
            return true;
        };
        let Some(payload) = payload else {
            self.ask_commands(&nick);
            return true;
        };
        let Some((prefix, commands)) = decode_bot_commands(payload) else {
            self.dropped_lines = self.dropped_lines.saturating_add(1);
            return true;
        };
        let key = self.isupport.fold(&nick).into_string();
        let mut known = self.bots.get(&key).cloned().unwrap_or_default();
        known.bot.nick = nick;
        known.bot.prefix = prefix;
        known.bot.commands = Some(commands);
        self.bots.insert(key.clone(), known);
        self.show_bot(&key, true);
        true
    }

    fn apply_announcement(&mut self, payload: &str) {
        let info = BotInfo::decode(payload).filter(|info| is_name(&info.bot.nick));
        let Some(BotInfo { removed, mut bot }) = info else {
            self.dropped_lines = self.dropped_lines.saturating_add(1);
            return;
        };
        let key = self.isupport.fold(&bot.nick).into_string();
        if removed {
            self.forget_bot(&key);
            return;
        }
        if let Some(channels) = &mut bot.channels {
            channels.retain(|channel| is_name(channel));
        }
        let mut known = KnownBot::new(bot, self.isupport.casemapping());
        // what the bot told us itself stays where the server says nothing about it
        if let Some(held) = self.bots.remove(&key) {
            known.bot.prefix = known.bot.prefix.or(held.bot.prefix);
            known.bot.commands = known.bot.commands.or(held.bot.commands);
            known.is_shown = held.is_shown;
        }
        self.bots.insert(key.clone(), known);
        self.show_bot(&key, true);
    }

    /// Tell the host about a bot that came to us, went away, or changed while it is here.
    pub(super) fn show_bot(&mut self, key: &str, is_changed: bool) {
        let Some(known) = self.bots.get(key) else {
            return;
        };
        let is_here = self.is_here(known);
        if let Some(known) = self.bots.get_mut(key) {
            let was_here = core::mem::replace(&mut known.is_shown, is_here);
            if was_here != is_here || is_here && is_changed {
                let nick = known.bot.nick.clone();
                self.events.push_back(Event::BotsChanged { nick });
            }
        }
    }

    pub(super) fn show_bots(&mut self) {
        for key in self.bots.keys() {
            self.show_bot(&key, false);
        }
    }

    fn forget_bot(&mut self, key: &str) {
        if let Some(known) = self.bots.remove(key).filter(|known| known.is_shown) {
            let nick = known.bot.nick;
            self.events.push_back(Event::BotsChanged { nick });
        }
    }

    /// Who sent this line, when they can be a bot for the chat it is in.
    ///
    /// The server announced them as one, or it marks them as one in its user list. In a channel
    /// they also have to be there.
    fn bot_behind(&mut self, message: &RawMessage) -> Option<String> {
        let nick = message.source.as_ref()?.name.clone();
        let who = self.isupport.fold(&nick);
        let chat = session::chat_of(&self.context(None), message)?;
        if chat.is_channel && self.model.member(&chat.key, &who).is_none() {
            return None;
        }
        (self.is_marked_as_bot(&who) || self.bots.get(who.as_str()).is_some()).then_some(nick)
    }

    /// The bots that are of use to us, in the order in which they get a command that several of them
    /// offer.
    ///
    /// A server announces the ones of channels we are not in too.
    pub(super) fn bots_here(&self) -> impl Iterator<Item = &Bot> {
        self.bots
            .by_rank()
            .into_iter()
            .filter(|known| self.is_here(known))
            .map(|known| &known.bot)
    }

    fn is_here(&self, KnownBot { bot, channels, .. }: &KnownBot) -> bool {
        if self.model.me.modes.contains('o') {
            return true;
        }
        if bot.status.is_some_and(|status| status != BotStatus::Active) {
            return false;
        }
        let key = self.isupport.fold(&bot.nick);
        // the server can keep most members of a large channel from us, and still say where a bot is
        let is_in = |channel: &CaseFolded| {
            self.model.member(channel, &key).is_some()
                || channels.contains(channel) && self.is_member(channel)
        };
        bot.network
            || self.model.conversation(&key).is_some()
            || self.model.channels().any(|(channel, _)| is_in(channel))
    }

    /// Forget the bots we lost with a channel. The server announces them again when we are back, and
    /// we ask the others again.
    fn forget_lost_bots(&mut self) {
        for key in self.bots.keys() {
            if self
                .bots
                .get(&key)
                .is_some_and(|known| !self.is_here(known))
            {
                self.forget_bot(&key);
            }
        }
    }

    fn is_marked_as_bot(&self, who: &CaseFolded) -> bool {
        self.model.person(who).is_some_and(|person| person.bot)
    }

    /// Ask the bots that this line brought to us for their commands, and forget the ones it took away.
    ///
    /// The server tells us itself about the ones in its directory, and about their changes.
    pub(super) fn meet_bots(&mut self, message: &RawMessage, changes: &[ModelChange]) {
        self.move_bots(message, changes);
        let mut met = Vec::new();
        if message.is("JOIN") {
            // a bot that comes back can have other commands
            let sender = message.source.as_ref().map(|source| source.name.clone());
            met.extend(sender.filter(|nick| {
                let known = self.bots.get(self.isupport.fold(nick).as_str());
                known.is_none_or(|known| known.bot.id.is_none())
            }));
        }
        for change in changes {
            if let ModelChange::MembersReset { channel } = change {
                let members = self.model.members(&self.isupport.fold(channel));
                let is_new = |nick: &String| {
                    let key = self.isupport.fold(nick);
                    self.bots.get(key.as_str()).is_none()
                };
                met.extend(members.map(|member| member.person.nick).filter(is_new));
            }
        }
        for nick in met {
            let key = self.isupport.fold(&nick);
            if key != self.our_key() && self.is_marked_as_bot(&key) {
                self.ask_commands(&nick);
            }
        }
    }

    /// Follow the bots we know to where this line took them, and us.
    fn move_bots(&mut self, message: &RawMessage, changes: &[ModelChange]) {
        let casemapping = self.isupport.casemapping();
        for change in changes {
            match change {
                ModelChange::ChannelRenamed { from, to } => {
                    let (from, key) = (self.isupport.fold(from), self.isupport.fold(to));
                    for bot in self.bots.keys() {
                        let known = self.bots.get_mut(&bot);
                        let is_it = |known: &mut KnownBot| {
                            known.leave(&from, casemapping) && known.join(key.clone(), to)
                        };
                        if known.is_some_and(is_it) {
                            self.show_bot(&bot, true);
                        }
                    }
                }
                ModelChange::ChannelParted { .. } => self.forget_lost_bots(),
                ModelChange::ChannelJoined { .. }
                | ModelChange::OurModesChanged { .. }
                | ModelChange::MembersReset { .. } => {
                    self.show_bots();
                }
                _ => {}
            }
        }
        let sender = message.source.as_ref().map(|source| source.name.as_str());
        let first = message.param(0).unwrap_or_default();
        let who = if message.is("KICK") {
            message.param(1)
        } else {
            sender
        };
        let who = self.isupport.fold(who.unwrap_or_default());
        let first_key = self.isupport.fold(first);
        if message.is("NICK") {
            let key = first_key.into_string();
            if self.bots.rename(who.as_str(), key.clone(), first) {
                self.show_bot(&key, true);
            }
            return;
        }
        let is_changed = self.bots.get_mut(who.as_str()).is_some_and(|known| {
            match message.command.to_ascii_uppercase().as_str() {
                "JOIN" => known.join(first_key.clone(), first),
                "PART" | "KICK" => known.leave(&first_key, casemapping),
                "QUIT" => known.quit(),
                _ => false,
            }
        });
        self.show_bot(who.as_str(), is_changed);
        // what we say to a bot begins a conversation with it
        self.show_bot(first_key.as_str(), false);
    }

    fn ask_commands(&mut self, nick: &str) {
        if self.missing_for([BOT_QUERY_TAG]).is_some() {
            return;
        }
        let key = self.isupport.fold(nick);
        if self.bots.get(key.as_str()).is_none() {
            let mut known = KnownBot::default();
            known.bot.nick = nick.to_string();
            if !self.bots.insert(key.as_str().to_string(), known) {
                return;
            }
            self.show_bot(key.as_str(), true);
        }
        let mut line = RawMessage::new("TAGMSG", [nick]);
        line.tags.set(MessageTag::flag(BOT_QUERY_TAG));
        self.pacer.queue_once(Lane::Profile, line);
        self.release_paced();
    }

    /// The bot that runs a command in a chat, and the command as that bot spells it.
    fn bot_command(
        &self,
        target: &str,
        bot: Option<&str>,
        name: &str,
    ) -> Option<(&Bot, &BotCommand)> {
        if bot.is_none() && self.commands.contains(name) {
            return None;
        }
        let chat = self.isupport.fold(target);
        let wanted = bot.map(|nick| self.isupport.fold(nick));
        self.bots
            .by_rank()
            .into_iter()
            .find_map(|KnownBot { bot, .. }| {
                let key = self.isupport.fold(&bot.nick);
                let is_here = key == chat || self.model.member(&chat, &key).is_some();
                if !is_here || wanted.as_ref().is_some_and(|wanted| *wanted != key) {
                    return None;
                }
                let is_it = |command: &&BotCommand| command.name.eq_ignore_ascii_case(name);
                Some((bot, bot.commands.iter().flatten().find(is_it)?))
            })
    }

    pub(super) fn run_bot_command(
        &mut self,
        target: &str,
        bot: Option<&str>,
        name: &str,
        options: &BTreeMap<String, Secret>,
        is_private: bool,
    ) {
        match self.invocation(target, bot, name, options, is_private) {
            Ok(line) => {
                self.send_line(&line);
            }
            Err(reason) => self.refuse("run_bot_command", reason),
        }
    }

    /// The line that runs a bot command.
    ///
    /// In public it goes to the channel and names its bot. In private it goes to the bot and names
    /// the channel.
    fn invocation(
        &self,
        target: &str,
        bot: Option<&str>,
        name: &str,
        options: &BTreeMap<String, Secret>,
        is_private: bool,
    ) -> Result<RawMessage, Refusal> {
        use base64::Engine as _;

        let invalid = |argument: &str| Refusal::Invalid {
            argument: argument.to_string(),
        };
        let (bot, command) = self
            .bot_command(target, bot, name)
            .ok_or(Refusal::UnknownBotCommand)?;
        let written = command
            .write_options(options)
            .map_err(|(option, problem)| Refusal::BotOption { option, problem })?;
        let has_password = options
            .iter()
            .any(|(name, value)| command.takes_password(name) && !value.expose().is_empty());
        if has_password && !self.may_send_secrets() {
            return Err(Refusal::InsecureLink);
        }

        let payload = crate::json::Object::new()
            .text("name", &command.name)
            .object("options", written);
        let (to, payload) = if !self.isupport.is_channel(target) {
            if !command.pm {
                return Err(invalid("target"));
            }
            (target, payload)
        } else if is_private || has_password || !command.public {
            if !command.private {
                return Err(invalid(if command.public { "private" } else { "target" }));
            }
            (bot.nick.as_str(), payload.text("channel", target))
        } else {
            (target, payload.text("bot", &bot.nick))
        };
        let value = base64::engine::general_purpose::STANDARD.encode(payload.close());
        if BOT_COMMAND_TAG.len() + "@= ".len() + value.len() > MAX_CLIENT_TAG_BYTES {
            return Err(Refusal::TooLong);
        }
        let mut line = RawMessage::new("TAGMSG", [to]);
        line.tags.set(MessageTag::new(BOT_COMMAND_TAG, value));
        Ok(line)
    }
}
