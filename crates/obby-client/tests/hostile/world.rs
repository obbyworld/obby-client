//! The two clients, their hosts, and the server between them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use obby_client::proto::{MessageTag, MessageTags, RawMessage, format_server_time};
use obby_client::{
    Bot, Client, Command, Config, ConnectionPhase, EncryptionAction, EncryptionState, Event,
    ModelChange, Now, ReadMarker, SaslCredentials, SavedKeys, SavedTarget, TargetSummary,
    TokenKind, WANTED_CAPS, from_json,
};

use super::words::Random;

const NAMES: [&str; 2] = ["me", "bob[~"];
const NOON_MS: u64 = 1_788_688_800_000;
/// Every password and token has this in it.
const SECRET: &str = "HUSH";
/// After this long nobody is composing a message any more.
const LONG_MS: u64 = 60_000;

struct Seat {
    client: Client,
    is_up: bool,
    now: Now,
    /// The nick the server knows.
    nick: String,
    /// What this client wrote and the server has not read.
    up: VecDeque<String>,
    /// What the other one said and this client has not read.
    down: VecDeque<String>,
    /// How often each send and each page the host asked for ended.
    ends: BTreeMap<u64, u32>,
    /// The unread messages and mentions the host was told.
    counts: Vec<(String, (u32, u32))>,
    /// The bots the host read when it last heard of a change.
    bots: Vec<Bot>,
    saved: SavedKeys,
    private: Vec<String>,
    /// The safety number the host showed last.
    number: String,
}

pub(crate) struct World {
    seed: u64,
    random: Random,
    seats: [Seat; 2],
    ids: u64,
    /// How often the server misbehaves, of ten times.
    wildness: usize,
    lacks_caps: bool,
    /// What the two said to each other, for the history.
    said: Vec<String>,
    log: VecDeque<String>,
}

impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            println!("SEED={} ended with", self.seed);
            for line in &self.log {
                println!("  {line}");
            }
        }
    }
}

fn config(nick: &str, random: &mut Random) -> Config {
    let sasl = match random.below(5) {
        0 => None,
        1 => Some(SaslCredentials::Bearer {
            token: SECRET.into(),
            kind: TokenKind::Jwt,
            provider: None,
        }),
        at => Some(SaslCredentials::Password {
            username: if at == 2 { "acc2" } else { "acc" }.into(),
            password: SECRET.into(),
        }),
    };
    Config {
        sasl,
        password: random.one_in(3).then(|| SECRET.into()),
        alt_nicks: vec!["me2".into()],
        retention: [5, 50, 500][random.below(3)],
        ..Config::new(nick)
    }
}

fn is_encrypted(chat: &TargetSummary) -> bool {
    let plain = [EncryptionState::None, EncryptionState::OfferReceived];
    !chat.is_channel && !plain.contains(&chat.encryption)
}

impl Seat {
    fn new(index: usize, random: &mut Random) -> Self {
        let mut client = Client::new(config(NAMES[index], random));
        client.seed_random([u8::try_from(random.below(256)).expect("a byte"); 32]);
        client.load_keys(SavedKeys::default());
        Self {
            client,
            is_up: false,
            now: Now {
                monotonic_ms: 0,
                unix_ms: NOON_MS,
            },
            nick: NAMES[index].into(),
            up: VecDeque::new(),
            down: VecDeque::new(),
            ends: BTreeMap::new(),
            counts: Vec::new(),
            bots: Vec::new(),
            saved: SavedKeys::default(),
            private: Vec::new(),
            number: String::new(),
        }
    }

    fn is_same(&self, one: &str, other: &str) -> bool {
        self.client.casemapping().eq(one, other)
    }

    /// The host starts from what the client says now.
    fn read_counts(&mut self) {
        let chats = self.client.targets().into_iter();
        self.counts = chats
            .map(|chat| (chat.name, (chat.unread, chat.mentions)))
            .collect();
    }

    /// A chat that is gone can leave another one of its name, because a server that changes CHANTYPES
    /// can make a channel and a person share one.
    fn read_count(&mut self, name: &str) {
        let chats = self.client.targets();
        match chats.iter().find(|chat| self.is_same(&chat.name, name)) {
            Some(chat) => self.hear_count(chat.name.clone(), (chat.unread, chat.mentions)),
            None => self.hear_count(name.to_string(), (0, 0)),
        }
    }

    fn hear_count(&mut self, target: String, count: (u32, u32)) {
        let casemapping = self.client.casemapping();
        self.counts
            .retain(|(name, _)| !casemapping.eq(name, &target));
        self.counts.push((target, count));
    }

    fn hear_change(&mut self, change: ModelChange) {
        match change {
            ModelChange::MessageAdded {
                target,
                unread,
                mentions,
                ..
            }
            | ModelChange::MessageReplaced {
                target,
                unread,
                mentions,
                ..
            }
            | ModelChange::ReadMarkerMoved {
                target,
                unread,
                mentions,
                ..
            } => self.hear_count(target, (unread, mentions)),
            ModelChange::ChannelRenamed { from, to } | ModelChange::NickChanged { from, to } => {
                let casemapping = self.client.casemapping();
                for (name, _) in &mut self.counts {
                    if casemapping.eq(name, &from) {
                        name.clone_from(&to);
                    }
                }
                self.read_count(&from);
            }
            ModelChange::ChannelParted { channel: name, .. }
            | ModelChange::ConversationForgotten { nick: name } => self.read_count(&name),
            _ => {}
        }
    }

    fn end(&mut self, id: u64) {
        let ends = self.ends.get_mut(&id).expect("an id of the host");
        *ends += 1;
        assert_eq!(*ends, 1, "{id} ended twice");
    }

    fn hides(&self, shown: &str) {
        assert!(!shown.contains(SECRET), "a secret in {shown}");
        let private = self.private.iter().find(|text| shown.contains(&**text));
        assert_eq!(private, None, "a private text in {shown}");
    }

    fn check(&self) {
        self.hides(&format!("{:?}", self.client));
        assert_eq!(self.client.state().bots, self.bots, "a silent change");
        let chats = self.client.targets();
        for chat in &chats {
            let is_it = |other: &&TargetSummary| self.is_same(&other.name, &chat.name);
            if chats.iter().filter(is_it).count() > 1 {
                continue;
            }
            self.check_counts(chat);
            let held = self.client.messages(&chat.name, None, usize::MAX);
            let ids: Vec<_> = held.iter().filter_map(|held| held.msgid.as_ref()).collect();
            let different: BTreeSet<_> = ids.iter().collect();
            assert_eq!(ids.len(), different.len(), "a message twice: {chat:?}");
            if chat.is_channel {
                let modes = chat.modes.keys().map(char::to_string);
                let mut modes = modes.chain(chat.named_modes.keys().cloned());
                let is_moderated = modes.any(|mode| mode == "m" || mode == "moderated");
                assert!(chat.may_write || is_moderated, "{chat:?}");
                let members = self.client.members(&chat.name);
                assert_eq!(members.len(), chat.member_count, "{}", chat.name);
            }
        }
    }

    fn check_counts(&self, chat: &TargetSummary) {
        let count = (chat.unread, chat.mentions);
        let told = self.counts.iter().rev();
        let told = told
            .filter(|(name, _)| self.is_same(name, &chat.name))
            .map(|(_, count)| *count);
        assert_eq!(told.max().unwrap_or_default(), count, "{}", chat.name);
        let ReadMarker::At { time_ms } = chat.read_marker else {
            return;
        };
        let held = self.client.messages(&chat.name, None, usize::MAX);
        let unread = held.iter().filter(|message| {
            let is_news = message.is_said() && !message.own && message.redacted.is_none();
            is_news && message.key.time_ms > time_ms
        });
        assert_eq!(unread.count(), chat.unread as usize, "{}", chat.name);
    }
}

impl World {
    pub(crate) fn new(seed: u64) -> Self {
        let mut random = Random::new(seed);
        let seats = [0, 1].map(|index| Seat::new(index, &mut random));
        let mut world = Self {
            seed,
            random,
            seats,
            ids: 0,
            wildness: usize::try_from(seed % 11).expect("small"),
            lacks_caps: seed.is_multiple_of(5),
            said: Vec::new(),
            log: VecDeque::new(),
        };
        if !seed.is_multiple_of(3) {
            world.encrypt();
        }
        world
    }

    pub(crate) fn private_texts(&self) -> usize {
        self.seats.iter().map(|seat| seat.private.len()).sum()
    }

    /// Take both offline, after which nothing is open. Returns how many sends and pages there were.
    pub(crate) fn finish(mut self) -> usize {
        for index in [0, 1] {
            self.drop_link(index);
            self.seats[index].check();
        }
        self.seats.iter().map(|seat| seat.ends.len()).sum()
    }

    pub(crate) fn step(&mut self) {
        let index = self.random.below(2);
        let is_up = self.seats[index].is_up;
        match self.random.below(100) {
            0..=37 => self.serve(index),
            38..=52 => self.deliver(index),
            53..=64 if is_up && self.random.below(10) < self.wildness => self.misbehave(index),
            65..=81 => self.command(index),
            82..=88 => self.pass_time(index),
            89 => self.set_clock(index),
            90 if is_up && self.random.one_in(4) => self.drop_link(index),
            91..=94 if !is_up => self.connect(index),
            95 if self.random.one_in(6) => self.configure(index),
            96 if self.random.one_in(4) => self.restart(index),
            97 if self.random.one_in(8) => self.load_keys(index),
            _ => self.seats[index].check(),
        }
    }

    fn note(&mut self, index: usize, what: &str) {
        if self.log.len() == 60 {
            self.log.pop_front();
        }
        let what: String = what.chars().take(300).collect();
        self.log.push_back(format!("{} {what}", NAMES[index]));
    }

    /// Read everything the client has for its host and its server.
    fn drain(&mut self, index: usize) {
        while let Some(bytes) = self.seats[index].client.poll_transmit() {
            let line = String::from_utf8(bytes).expect("text");
            let line = line.strip_suffix("\r\n").expect("a whole line");
            assert!(!line.contains(['\r', '\n', '\0']), "more than one: {line}");
            RawMessage::parse(line).expect("a line of the protocol");
            self.note(index, &format!("writes {line}"));
            let seat = &mut self.seats[index];
            let private = seat.private.iter().find(|text| line.contains(&**text));
            assert_eq!(private, None, "a private text in {line}");
            if seat.is_up {
                seat.up.push_back(line.to_string());
            }
        }
        let mut is_dead = false;
        while let Some(event) = self.seats[index].client.poll_event() {
            let shown = format!("{event:?}");
            self.note(index, &shown);
            let seat = &mut self.seats[index];
            seat.hides(&shown);
            match event {
                Event::SendConfirmed { id }
                | Event::SendFailed { id, .. }
                | Event::HistoryPage { id: Some(id), .. }
                | Event::HistoryFailed { id, .. } => seat.end(id),
                Event::ModelChanged { change } => seat.hear_change(change),
                Event::BotsChanged { .. } => seat.bots = seat.client.state().bots,
                Event::KeysChanged { saved } => seat.saved = saved,
                Event::EncryptionChanged {
                    safety_number: Some(number),
                    ..
                } => seat.number = number,
                Event::LinkDead => is_dead = true,
                _ => {}
            }
        }
        if is_dead && self.seats[index].is_up {
            self.drop_link(index);
        }
    }

    fn connect(&mut self, index: usize) {
        self.note(index, "connects");
        let is_secure = !self.random.one_in(20);
        let seat = &mut self.seats[index];
        seat.is_up = true;
        seat.client.handle_connected(is_secure, seat.now);
        self.drain(index);
    }

    fn drop_link(&mut self, index: usize) {
        self.note(index, "loses the connection");
        let seat = &mut self.seats[index];
        seat.is_up = false;
        seat.up.clear();
        seat.down.clear();
        seat.client.handle_disconnected();
        seat.bots.clear();
        self.drain(index);
        let open = self.seats[index].ends.iter().find(|(_, ends)| **ends == 0);
        assert_eq!(open, None, "nothing is open without a connection");
    }

    fn hear(&mut self, index: usize, line: &str) {
        self.note(index, &format!("hears {line}"));
        let bytes = format!("{line}\r\n").into_bytes();
        let cut = self.random.below(bytes.len());
        let seat = &mut self.seats[index];
        seat.client.handle_bytes(&bytes[..cut], seat.now);
        seat.client.handle_bytes(&bytes[cut..], seat.now);
        self.drain(index);
    }

    fn deliver(&mut self, index: usize) {
        if let Some(line) = self.seats[index].down.pop_front() {
            self.hear(index, &line);
        }
    }

    /// Say something no server should.
    fn misbehave(&mut self, index: usize) {
        let lines: Vec<&str> = include_str!("lines.txt").lines().collect();
        let nick = self.seats[index].nick.clone();
        let known = |gap: &str| (gap == "me").then(|| nick.clone());
        let mut line = self.random.pick(&lines).to_string();
        for (chance, tag) in [
            (3, "time=<time>"),
            (3, "msgid=<m>"),
            (4, "batch=<b>"),
            (6, "label=<x>"),
            (6, "+typing=active"),
            (10, "+draft/react=👍;+reply=<m>"),
            (12, "account=<a>"),
            (15, "+obby.world/e2ee=1|c"),
        ] {
            if self.random.one_in(chance) {
                line = match line.strip_prefix('@') {
                    Some(rest) => format!("@{tag};{rest}"),
                    None => format!("@{tag} {line}"),
                };
            }
        }
        let line = self.random.fill(&line, &known);
        self.hear(index, &line);
    }

    /// Have the host ask for something.
    fn command(&mut self, index: usize) {
        let commands: Vec<&str> = include_str!("commands.txt").lines().collect();
        let template = self.random.pick(&commands);
        self.ids += 1;
        let id = self.ids;
        let peer = &self.seats[1 - index];
        let names = [NAMES[1 - index], &peer.nick, "BOB{^", "eve", "amy~"];
        let to = self.random.pick(&names).to_string();

        let seat = &mut self.seats[index];
        let is_the_peer = |chat: &TargetSummary| seat.client.casemapping().eq(&chat.name, &to);
        let is_private = seat.client.phase() == ConnectionPhase::Registered
            && (seat.client.targets().iter()).any(|chat| is_the_peer(chat) && is_encrypted(chat));
        let mut text = "hello".to_string();
        if is_private && template.contains("<text>") {
            text = format!("PRIVATE{id}x");
            seat.private.push(text.clone());
            text = text.repeat([1, 1, 80][self.random.below(3)]);
        }
        if template.contains("<id>") {
            seat.ends.insert(id, 0);
        }
        let known = |gap: &str| match gap {
            "id" => Some(id.to_string()),
            "to" => Some(to.clone()),
            "text" => Some(text.clone()),
            "number" => Some(seat.number.clone()),
            "now" => Some(seat.now.unix_ms.to_string()),
            _ => None,
        };
        let json = self.random.fill(template, &known);
        let json: String = json.chars().map(escaped).collect();
        let command: Command = from_json(&json).expect(&json);
        let shown = format!("{command:?}");
        assert!(!shown.contains(SECRET), "a secret in {shown}");
        self.note(index, &shown);
        let seat = &mut self.seats[index];
        seat.client.send(command, seat.now);
        self.drain(index);
    }

    fn pass_time(&mut self, index: usize) {
        let ms = [1, 100, 1000, 7000, LONG_MS, 3_600_000, 86_400_000][self.random.below(7)];
        let is_checked = self.random.one_in(8);
        self.note(index, &format!("waits {ms} ms"));
        let seat = &mut self.seats[index];
        seat.now.monotonic_ms += ms;
        seat.now.unix_ms = seat.now.unix_ms.saturating_add(ms);
        if is_checked {
            seat.client.check_link(seat.now);
        }
        for _ in 0..50 {
            let seat = &mut self.seats[index];
            let is_due = |at_ms| at_ms <= seat.now.monotonic_ms;
            if !seat.client.poll_timeout().is_some_and(is_due) {
                let typing = |chat: &TargetSummary| !chat.typing.is_empty();
                let is_typing = ms >= LONG_MS && seat.client.targets().iter().any(typing);
                assert!(!is_typing, "somebody types for longer than {ms} ms");
                return;
            }
            seat.client.tick(seat.now);
            self.drain(index);
        }
        panic!("the client wants to be woken for a moment that is over");
    }

    fn set_clock(&mut self, index: usize) {
        let which = self.random.below(5);
        let now = &mut self.seats[index].now;
        now.unix_ms = match which {
            0 => now.unix_ms.saturating_sub(5000),
            1 => 0,
            2 => now.unix_ms.saturating_add(10 * 365 * 86_400_000),
            _ => NOON_MS + now.monotonic_ms,
        };
        let unix_ms = now.unix_ms;
        self.note(index, &format!("sets the clock to {unix_ms}"));
    }

    fn configure(&mut self, index: usize) {
        let config = config(NAMES[index], &mut self.random);
        self.note(index, &format!("{config:?}"));
        let seat = &mut self.seats[index];
        seat.hides(&format!("{config:?}"));
        seat.client.update_config(config);
        seat.client.reconnect_now();
        self.drain(index);
        self.seats[index].read_counts();
    }

    fn load_keys(&mut self, index: usize) {
        self.note(index, "loads its keys");
        let is_broken = self.random.one_in(4);
        let seat = &mut self.seats[index];
        seat.client.load_keys(if is_broken {
            SavedKeys::malformed()
        } else {
            seat.saved.clone()
        });
        self.drain(index);
    }

    /// Start the host again with what it stored.
    fn restart(&mut self, index: usize) {
        self.drop_link(index);
        self.note(index, "starts again");
        let new = Seat::new(index, &mut self.random);
        let seat = &mut self.seats[index];
        let chats = seat.client.targets().into_iter().map(|chat| SavedTarget {
            messages: (seat.client.messages(&chat.name, None, usize::MAX))
                .into_iter()
                .cloned()
                .collect(),
            name: chat.name,
            is_channel: chat.is_channel,
            key: None,
            topic: chat.topic,
            read_marker: chat.read_marker,
        });
        let chats = chats.collect();
        seat.client = new.client;
        seat.client.load_keys(seat.saved.clone());
        seat.client.restore(chats, None);
        self.drain(index);
        self.seats[index].read_counts();
    }

    /// Have both encrypt their chat, the way two users do.
    fn encrypt(&mut self) {
        for index in [0, 1] {
            self.connect(index);
        }
        self.settle();
        for index in [0, 1] {
            let nick = self.seats[1 - index].nick.clone();
            let seat = &mut self.seats[index];
            let safety_number = seat.number.clone();
            let action = match index {
                0 => EncryptionAction::Start,
                _ => EncryptionAction::Accept { safety_number },
            };
            let command = Command::Encryption { nick, action };
            seat.client.send(command, seat.now);
            self.drain(index);
            self.settle();
        }
    }

    fn settle(&mut self) {
        for index in [0, 1].repeat(6) {
            while !self.seats[index].up.is_empty() || !self.seats[index].down.is_empty() {
                self.serve(index);
                self.deliver(index);
            }
            let seat = &mut self.seats[index];
            seat.now.monotonic_ms += 1100;
            seat.client.tick(seat.now);
            self.drain(index);
        }
    }

    /// Answer the next line of a client, the way a server does.
    fn serve(&mut self, index: usize) {
        let Some(line) = self.seats[index].up.pop_front() else {
            return;
        };
        let line = RawMessage::parse(&line).expect("a line of the protocol");
        let nick = self.seats[index].nick.clone();
        let first = line.param(0).unwrap_or_default();
        let is_registered = self.seats[index].client.phase() == ConnectionPhase::Registered;
        match line.command.as_str() {
            "CAP" if first == "LS" => {
                let mut caps = WANTED_CAPS.to_vec();
                caps.retain(|_| !self.lacks_caps || !self.random.one_in(6));
                let caps = caps.join(" ");
                let caps = caps.replace(" sasl ", " sasl=PLAIN,IRCV3BEARER ");
                self.hear(index, &format!(":s CAP * LS :{caps}"));
            }
            "CAP" if first == "REQ" => {
                let names = line.param(1).unwrap_or_default();
                self.hear(index, &format!(":s CAP * ACK :{names}"));
            }
            "CAP" if first == "END" => self.welcome(index),
            "AUTHENTICATE" if ["PLAIN", "IRCV3BEARER"].contains(&first) => {
                self.hear(index, "AUTHENTICATE +");
            }
            "AUTHENTICATE" => {
                self.hear(index, &format!(":s 900 {nick} {nick}!u@h acc :in"));
                self.hear(index, &format!(":s 903 {nick} :done"));
            }
            "NICK" if is_registered => {
                self.hear(index, &format!(":{nick}!u@h NICK {first}"));
                self.seats[index].nick = first.to_string();
            }
            "PING" => self.hear(index, &format!(":s PONG s :{first}")),
            "JOIN" => {
                self.hear(index, &format!(":{nick}!u@h JOIN {first}"));
                self.hear(index, &format!(":s 353 {nick} = {first} :@{nick} bob eve"));
                self.hear(index, &format!(":s 366 {nick} {first} :end"));
                self.hear(index, &format!(":s 352 {nick} {first} u h s bob HB :0 Bot"));
            }
            "TAGMSG" if line.tags.contains("obsidianirc/rtc") => {
                let call = self.random.fill("<rtc>", &|_| None);
                self.hear(index, &format!("@obsidianirc/rtc={call} :s TAGMSG {nick}"));
            }
            "TAGMSG" if line.tags.contains("+draft/bot-cmds-query") => {
                let offer = self.random.fill("<offer>", &|_| None);
                let line = format!("@+draft/bot-cmds={offer} :{first}!u@h TAGMSG {nick}");
                self.hear(index, &line);
            }
            "PRIVMSG" | "NOTICE" | "TAGMSG" => self.relay(index, line),
            "CHATHISTORY" if !self.random.one_in(4) => self.replay(index, &line),
            _ => {}
        }
    }

    fn welcome(&mut self, index: usize) {
        let casemapping = self.random.pick(&["ascii", "rfc1459"]);
        let nick = self.seats[index].client.nick().to_string();
        self.seats[index].nick.clone_from(&nick);
        self.hear(index, &format!(":s 001 {nick} :hi"));
        let tokens = "BOT=B CHANTYPES=#^$ PREFIX=(qaohv)~&@%+ CHATHISTORY=50 MONITOR=100 WHOX";
        self.hear(
            index,
            &format!(":s 005 {nick} CASEMAPPING={casemapping} {tokens} :are supported"),
        );
    }

    /// Send a message on to the other one, and back to who wrote it.
    fn relay(&mut self, index: usize, mut line: RawMessage) {
        let label = line
            .tag("label")
            .map(|label| MessageTag::new("label", label));
        let theirs = line.tags.iter().filter(|tag| tag.is_client_only());
        let mut tags = MessageTags::from_iter(theirs.cloned());
        self.ids += 1;
        tags.set(MessageTag::new("msgid", format!("r{}", self.ids)));
        let time = format_server_time(self.seats[index].now.unix_ms);
        tags.set(MessageTag::new("time", time));
        line.tags = tags;
        line.source = RawMessage::parse(&format!(":{}!u@h X", self.seats[index].nick))
            .expect("a source")
            .source;
        let relayed = line.to_string();
        let target = line.param(0).unwrap_or_default().to_string();
        let other = &mut self.seats[1 - index];
        let is_for_them = target.starts_with('#') || other.is_same(&target, &other.nick);
        if other.is_up && is_for_them && !self.random.one_in(12) {
            other.down.push_back(relayed.clone());
        }
        self.said.push(relayed);
        if !self.random.one_in(12) {
            if let Some(label) = label {
                line.tags.set(label);
            }
            self.hear(index, &line.to_string());
        }
    }

    /// Answer a request for history with some of what was said, in any order.
    fn replay(&mut self, index: usize, line: &RawMessage) {
        let label = line.tag("label");
        let label = label.map_or(String::new(), |label| format!("@label={label} "));
        let is_list = line.param(0) == Some("TARGETS");
        let chat = line.param(1).unwrap_or_default();
        let kind = if is_list {
            "draft/chathistory-targets".to_string()
        } else {
            format!("chathistory {chat}")
        };
        self.hear(index, &format!("{label}:s BATCH +h {kind}"));
        for _ in 0..self.random.below(4) {
            let old = "@msgid=<m>;time=<time> :eve!u@h PRIVMSG <chat> :old";
            let template = match self.said.len() {
                _ if is_list => "@x :s CHATHISTORY TARGETS n<x> <time>",
                0 => old,
                _ if self.random.one_in(2) => old,
                count => &self.said[self.random.below(count)],
            };
            let known = |gap: &str| (gap == "chat").then(|| chat.to_string());
            let line = self.random.fill(template, &known);
            self.hear(index, &line.replacen('@', "@batch=h;", 1));
        }
        self.hear(index, ":s BATCH -h");
    }
}

/// A control character the way JSON writes it.
fn escaped(letter: char) -> String {
    if letter.is_control() {
        return format!("\\u{:04x}", u32::from(letter));
    }
    letter.to_string()
}
