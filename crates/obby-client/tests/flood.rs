//! A person who types, pastes and encrypts on servers that count what they are sent the way
//! `UnrealIRCd`, `ObbyIRCd`, Ergo, `InspIRCd` and Solanum do, and disconnect who sends too much.
//!
//! `PROPTEST_CASES` says how many runs to try, and `PROPTEST_RNG_SEED` which ones.
#![cfg(test)]

use obby_client::{
    ChatMessage, Client, Command, Config, EncryptionAction, EncryptionState, Event, HistoryRange,
    MessageKey, MessageKind, Now, SavedKeys, SavedTarget, SendFailure, SendOptions,
};
use obby_proto::{MessageSource, MessageTags, RawMessage};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::collections::{BTreeSet, VecDeque};

const CHATS: [&str; 5] = ["#one", "#two", "#three", "ann", "bob"];

/// Our chat with this person is encrypted.
const BOB: usize = 4;

/// The numbers each server has before an admin changes them, and the least of them where a version
/// or a group of users differs.
#[derive(Debug, Clone, Copy)]
enum Kind {
    /// A line costs this much, and as much again for every so many bytes. The server reads while the
    /// costs are less than 10 s ahead, and holds 8,000 bytes that it did not read.
    Unreal {
        cost_ms: u64,
        bytes: usize,
        /// What a page of history costs more, which is up to 5 s when it is full of long messages.
        page_ms: u64,
        /// The lines and the bytes it takes in one multiline message.
        batch: (usize, usize),
    },
    /// Five commands at once and then two a second. It leaves what it did not read in the socket.
    Ergo,
    /// Each command costs its penalty, and it reads while they are less than 10 s ahead. It counts
    /// what arrived before it reads any of it.
    Insp { recvq: usize, echoes: bool },
    /// Five lines at once and then two a second, and it holds 20 lines that it did not read.
    Solanum,
}

const KINDS: [Kind; 8] = [
    // people it knows for some hours, or with an account
    Kind::Unreal {
        cost_ms: 750,
        bytes: 180,
        page_ms: 400,
        batch: (15, 5250),
    },
    Kind::Unreal {
        cost_ms: 1_000,
        bytes: 90,
        page_ms: 400,
        batch: (7, 1500),
    },
    // ObbyIRCd has a file an admin can include, which sets this for people it does not trust
    Kind::Unreal {
        cost_ms: 1_000,
        bytes: 50,
        page_ms: 5_000,
        batch: (15, 5250),
    },
    Kind::Ergo,
    Kind::Insp {
        recvq: 10_240,
        echoes: false,
    },
    Kind::Insp {
        recvq: 4_096,
        echoes: false,
    },
    Kind::Insp {
        recvq: 4_096,
        echoes: true,
    },
    Kind::Solanum,
];

impl Kind {
    fn is_slowest(self) -> bool {
        matches!(self, Self::Unreal { bytes: 50, .. })
    }

    fn echoes(self) -> bool {
        !matches!(self, Self::Insp { echoes: false, .. })
    }

    /// How many channels a `JOIN` takes.
    fn joins(self) -> usize {
        match self {
            Self::Unreal { .. } => usize::MAX,
            Self::Ergo | Self::Insp { .. } | Self::Solanum => 4,
        }
    }

    /// What it says about that.
    fn targets(self) -> &'static str {
        match self {
            Self::Unreal { .. } => "TARGMAX=JOIN:,PRIVMSG:4",
            Self::Ergo => "TARGMAX=NAMES:1,PRIVMSG:4",
            Self::Insp { .. } => "MAXTARGETS=20",
            Self::Solanum => "TARGMAX=PRIVMSG:4,MONITOR:",
        }
    }

    fn capabilities(self) -> String {
        let basic = "message-tags server-time batch";
        let echo = "echo-message labeled-response";
        let more = "draft/chathistory draft/read-marker draft/metadata-2";
        match self {
            Self::Unreal {
                batch: (lines, bytes),
                ..
            } => {
                format!("{basic} {echo} {more} draft/multiline=max-bytes={bytes},max-lines={lines}")
            }
            Self::Ergo => {
                format!("{basic} {echo} {more} draft/multiline=max-bytes=4096,max-lines=100")
            }
            Self::Insp { .. } | Self::Solanum if self.echoes() => format!("{basic} {echo}"),
            Self::Insp { .. } | Self::Solanum => basic.to_string(),
        }
    }

    /// How far ahead of the clock the costs may be for the server to read the next line.
    fn reads_until_ms(self) -> u64 {
        match self {
            Self::Unreal { .. } | Self::Insp { .. } => 10_000,
            // a line costs half a second here
            Self::Ergo | Self::Solanum => 2_500,
        }
    }

    fn cost_ms(self, line: &RawMessage) -> u64 {
        match self {
            Self::Unreal {
                cost_ms,
                bytes,
                page_ms,
                ..
            } => {
                let whole = line.to_string().len();
                let command = RawMessage {
                    tags: MessageTags::default(),
                    ..line.clone()
                };
                let command = command.to_string().len();
                let history = if line.is("CHATHISTORY") { page_ms } else { 0 };
                history + cost_ms * (1 + command / bytes + (whole - command) / bytes) as u64
            }
            Self::Insp { .. } => match line.command.as_str() {
                "PONG" => 0,
                "JOIN" => 2_000,
                _ => 1_000,
            },
            Self::Ergo | Self::Solanum => 500,
        }
    }
}

/// A server that counts what the client we test sends. It takes everything from Bob.
struct Server {
    kind: Kind,
    /// Everything that arrived and that the server did not read.
    unread: VecDeque<String>,
    caught_up_at_ms: u64,
    /// The batch that is open: the line that opened it, and the lines in it.
    batch: Option<Vec<RawMessage>>,
    is_registered: bool,
    joined: BTreeSet<String>,
}

impl Server {
    /// Take what arrived in one piece. The answer is why the server disconnects us.
    fn arrive(&mut self, lines: Vec<String>, now_ms: u64, out: &mut Answers) -> Result<(), String> {
        self.caught_up_at_ms = self.caught_up_at_ms.max(now_ms);
        self.unread.extend(lines);
        let bytes = |held: &VecDeque<String>| held.iter().map(|line| line.len() + 2).sum::<usize>();
        if let Kind::Insp { recvq, .. } = self.kind
            && bytes(&self.unread) > recvq
        {
            return Err(format!("{} bytes arrived", bytes(&self.unread)));
        }
        self.read(now_ms, out);
        let (lines, bytes) = (self.unread.len(), bytes(&self.unread));
        let is_flood = match self.kind {
            Kind::Unreal { .. } => bytes > 8_000,
            Kind::Solanum => lines > 20,
            Kind::Ergo | Kind::Insp { .. } => false,
        };
        if is_flood {
            return Err(format!("{lines} lines of {bytes} bytes wait"));
        }
        Ok(())
    }

    fn is_reading(&self, now_ms: u64) -> bool {
        let ahead_ms = self.caught_up_at_ms.saturating_sub(now_ms);
        !self.is_registered || ahead_ms < self.kind.reads_until_ms()
    }

    fn read(&mut self, now_ms: u64, out: &mut Answers) {
        while self.is_reading(now_ms)
            && let Some(line) = self.unread.pop_front()
        {
            let line = RawMessage::parse(&line).expect("the engine writes lines that parse");
            if self.is_registered {
                self.caught_up_at_ms = self.caught_up_at_ms.max(now_ms) + self.cost_ms(&line);
            }
            self.answer(line, out);
        }
    }

    /// `UnrealIRCd` counts a multiline message when it ends, and never as more than 15 s.
    fn cost_ms(&self, line: &RawMessage) -> u64 {
        let (Kind::Unreal { cost_ms, bytes, .. }, Some(batch)) = (self.kind, &self.batch) else {
            return self.kind.cost_ms(line);
        };
        if !line.is("BATCH") {
            return 0;
        }
        let texts = batch.iter().skip(1).filter_map(|line| line.param(1));
        let units: usize = texts.map(|text| 1 + text.len() / bytes).sum();
        self.kind.cost_ms(line) + (cost_ms * (1 + units as u64)).min(15_000)
    }

    fn answer(&mut self, mut line: RawMessage, out: &mut Answers) {
        let param = |at: usize| line.param(at).unwrap_or_default().to_string();
        let label = line.tag("label").map(|label| format!("label={label}"));
        match line.command.as_str() {
            "CAP" if param(0) == "LS" => {
                out.us(format!(":s CAP * LS :{}", self.kind.capabilities()));
            }
            "CAP" if param(0) == "REQ" => out.us(format!(":s CAP * ACK :{}", param(1))),
            "CAP" => {
                self.is_registered = true;
                out.us(":s 900 me me!u@h me :You are logged in");
                out.us(":s 001 me :Welcome");
                let targets = self.kind.targets();
                out.us(format!(
                    ":s 005 me CHANTYPES=# CHATHISTORY=50 {targets} :are ok"
                ));
            }
            "PING" => out.us(format!(":s PONG s :{}", param(0))),
            "JOIN" => {
                let channels = param(0);
                let channels: Vec<&str> = channels.split(',').collect();
                assert!(channels.len() <= self.kind.joins(), "{line}");
                assert!(line.to_string().len() <= 510, "{line}");
                for channel in channels {
                    self.joined.insert(channel.into());
                    out.us(format!(":me!u@h JOIN {channel}"));
                }
            }
            "PART" => out.us(format!(":me!u@h PART {}", param(0))),
            "MARKREAD" => out.us(format!(":s MARKREAD {} *", param(0))),
            "CHATHISTORY" => {
                let label = label.map_or_else(String::new, |label| format!("@{label} "));
                if param(0) == "TARGETS" {
                    // everybody has something new, which is the most we can have to ask for
                    let named = |channel| {
                        let at = "2026-01-01T12:00:30.000Z";
                        format!("@batch=t :s CHATHISTORY TARGETS {channel} {at}\r\n")
                    };
                    let is_new = param(1).as_str() < "timestamp=2026-01-01T12:00:30";
                    let joined = self.joined.iter().filter(|_| is_new);
                    let named: String = joined.map(named).collect();
                    let batch = "draft/chathistory-targets";
                    out.us(format!("{label}:s BATCH +t {batch}\r\n{named}:s BATCH -t"));
                    return;
                }
                out.us(format!(
                    "{label}:s BATCH +h chathistory {}\r\n:s BATCH -h",
                    param(1)
                ));
            }
            "BATCH" if param(0).starts_with('+') => self.batch = Some(vec![line]),
            "BATCH" => {
                for mut line in self.batch.take().expect("a batch that is open") {
                    line.source = Some(MessageSource::parse("me!u@h"));
                    out.us(line.to_string());
                }
                out.us(format!(":s BATCH {}", param(0)));
            }
            "PRIVMSG" if self.batch.is_some() => self.batch.iter_mut().for_each(|batch| {
                batch.push(line.clone());
            }),
            "PRIVMSG" | "TAGMSG" => {
                let is_for_bob = param(0) == CHATS[BOB];
                line.source = Some(MessageSource::parse("me!u@h"));
                if self.kind.echoes() {
                    out.us(line.to_string());
                }
                if is_for_bob {
                    line.tags.remove("label");
                    out.to_bob.push(line.to_string());
                }
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Answers {
    to_us: Vec<String>,
    to_bob: Vec<String>,
}

impl Answers {
    fn us(&mut self, line: impl Into<String>) {
        self.to_us.push(line.into());
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    /// Somebody types this many characters, and sends them.
    Type {
        chat: usize,
        bytes: usize,
    },
    Paste {
        chat: usize,
        lines: usize,
        bytes: usize,
    },
    Wait {
        ms: u64,
    },
    /// The app shows the older messages of a chat.
    History {
        chat: usize,
    },
    /// The app shows a list of people.
    Profiles {
        people: usize,
    },
    /// The app opens this many channels.
    Join {
        channels: usize,
    },
    React {
        chat: usize,
        count: usize,
    },
    /// A script sends this many lines of its own.
    Raw {
        lines: usize,
        bytes: usize,
    },
}

struct World {
    now_ms: u64,
    /// How long a line takes to the server, and back.
    latency_ms: u64,
    us: Client,
    bob: Client,
    server: Server,
    up: VecDeque<(u64, Vec<String>)>,
    down: VecDeque<(u64, String)>,
    said: u64,
    /// The ids of the messages that did not end yet.
    waiting: BTreeSet<u64>,
    is_encrypted: bool,
    /// When we last wrote something.
    wrote_at_ms: u64,
    /// When we caught up on the last connection.
    caught_up_at_ms: Option<u64>,
}

impl World {
    fn new(kind: Kind, latency_ms: u64) -> Self {
        let client = |nick: &str, seed: u8| {
            let mut client = Client::new(Config::new(nick));
            client.seed_random([seed; 32]);
            client.load_keys(SavedKeys::default());
            client
        };
        let mut world = Self {
            now_ms: 0,
            latency_ms,
            us: client("me", 1),
            bob: client("bob", 2),
            server: Server {
                kind,
                unread: VecDeque::new(),
                caught_up_at_ms: 0,
                batch: None,
                is_registered: false,
                joined: BTreeSet::new(),
            },
            up: VecDeque::new(),
            down: VecDeque::new(),
            said: 0,
            waiting: BTreeSet::new(),
            is_encrypted: false,
            wrote_at_ms: 0,
            caught_up_at_ms: None,
        };
        let now = world.now();
        world.us.handle_connected(true, now);
        world.bob.handle_connected(true, now);
        for line in [
            &format!(":s CAP * LS :{}", kind.capabilities()),
            &format!(":s CAP * ACK :{}", kind.capabilities()),
            ":s 001 bob :Welcome",
        ] {
            world.tell_bob(line);
        }
        world.pass(5_000);
        for channel in &CHATS[..3] {
            world.ask(Command::Join {
                channel: (*channel).into(),
                key: None,
            });
        }
        world
    }

    fn now(&self) -> Now {
        Now {
            monotonic_ms: self.now_ms,
            unix_ms: 1_767_268_800_000 + self.now_ms,
        }
    }

    fn ask(&mut self, command: Command) {
        let now = self.now();
        self.us.send(command, now);
        self.settle();
    }

    fn encrypt(&mut self) {
        self.ask(Command::Encryption {
            nick: CHATS[BOB].into(),
            action: EncryptionAction::Start,
        });
        self.run_until(60_000, |world| world.is_encrypted);
        assert!(self.is_encrypted, "nobody took the offer");
    }

    fn say(&mut self, chat: usize, text: String) {
        self.said += 1;
        self.waiting.insert(self.said);
        self.ask(Command::Send {
            id: self.said,
            target: CHATS[chat].into(),
            text: text.into(),
            options: SendOptions::default(),
        });
    }

    /// Connect again, with this many channels and as many people we wrote with.
    fn come_back_to(&mut self, chats: usize) {
        self.pass(60_000);
        self.us.handle_disconnected();
        let named = |number| {
            [
                (format!("#room{number}"), true),
                (format!("p{number}"), false),
            ]
        };
        let saved = (0..chats).flat_map(named).map(|(name, is_channel)| {
            let key = MessageKey {
                time_ms: self.now().unix_ms - 60_000 - if is_channel { 1_000 } else { 0 },
                seq: 1,
            };
            let said = ChatMessage::new(key, "ann", MessageKind::Privmsg);
            SavedTarget {
                name,
                is_channel,
                messages: vec![said],
                ..SavedTarget::default()
            }
        });
        self.us.restore(saved.collect(), None);
        self.caught_up_at_ms = None;
        self.server.is_registered = false;
        let now = self.now();
        self.us.handle_connected(true, now);
        self.settle();
    }

    fn take(&mut self, step: Step) {
        match step {
            Step::Type { chat, bytes } => self.say(chat, words(bytes)),
            Step::Paste { chat, lines, bytes } => {
                self.say(chat, vec![words(bytes); lines].join("\n"));
            }
            Step::Wait { ms } => self.pass(ms),
            Step::History { chat } => self.ask(Command::History {
                id: 1,
                target: CHATS[chat].into(),
                range: HistoryRange::Latest,
                limit: 50,
            }),
            Step::Profiles { people } => self.ask(Command::FetchMetadata {
                targets: (0..people)
                    .map(|number| format!("person{number}"))
                    .collect(),
            }),
            Step::Join { channels } => (0..channels).for_each(|number| {
                self.ask(Command::Join {
                    channel: format!("#room{number}"),
                    key: None,
                });
            }),
            Step::React { chat, count } => (0..count).for_each(|number| {
                self.ask(Command::AddReaction {
                    target: CHATS[chat].into(),
                    msgid: format!("m{number}"),
                    emoji: "👍".into(),
                });
            }),
            Step::Raw { lines, bytes } => (0..lines).for_each(|_| {
                let line = format!("TOPIC #one :{}", words(bytes));
                self.ask(Command::SendRawLine { line: line.into() });
            }),
        }
    }

    fn pass(&mut self, ms: u64) {
        self.run_until(ms, |_| false);
    }

    /// Move the clock to each moment at which something happens, for this long at most.
    fn run_until(&mut self, ms: u64, is_done: impl Fn(&Self) -> bool) {
        let end_ms = self.now_ms + ms;
        self.settle();
        while !is_done(self) {
            let reads_at_ms = (!self.server.unread.is_empty()).then(|| {
                let costs = self.server.kind.reads_until_ms();
                self.server.caught_up_at_ms + 1 - costs.min(self.server.caught_up_at_ms)
            });
            let next = [
                self.us.poll_timeout(),
                self.bob.poll_timeout(),
                self.up.front().map(|(at_ms, _)| *at_ms),
                self.down.front().map(|(at_ms, _)| *at_ms),
                reads_at_ms,
            ];
            let next_ms = next.into_iter().flatten().min().unwrap_or(end_ms);
            self.now_ms = next_ms.max(self.now_ms).min(end_ms);
            self.settle();
            if next_ms >= end_ms {
                return;
            }
        }
    }

    /// Do everything that is due now.
    fn settle(&mut self) {
        loop {
            let now = self.now();
            let is_due = |client: &Client| {
                client
                    .poll_timeout()
                    .is_some_and(|due| due <= now.monotonic_ms)
            };
            if is_due(&self.us) {
                self.us.tick(now);
            }
            if is_due(&self.bob) {
                self.bob.tick(now);
                self.hear_bob();
            }
            self.collect();
            let mut out = Answers::default();
            if self
                .up
                .front()
                .is_some_and(|(at_ms, _)| *at_ms <= self.now_ms)
                && let Some((_, lines)) = self.up.pop_front()
            {
                let taken = self.server.arrive(lines, self.now_ms, &mut out);
                if let Err(reason) = taken {
                    let (kind, at_ms) = (self.server.kind, self.now_ms);
                    panic!("{kind:?} disconnects us at {at_ms} ms because {reason}");
                }
            } else if self
                .down
                .front()
                .is_some_and(|(at_ms, _)| *at_ms <= self.now_ms)
                && let Some((_, line)) = self.down.pop_front()
            {
                self.us.handle_bytes(format!("{line}\r\n").as_bytes(), now);
            } else {
                self.server.read(self.now_ms, &mut out);
                let is_quiet = out.to_us.is_empty() && out.to_bob.is_empty();
                if is_quiet && !is_due(&self.us) && !is_due(&self.bob) {
                    return;
                }
            }
            for line in &out.to_bob {
                self.tell_bob(line);
            }
            let at_ms = self.now_ms + self.latency_ms;
            self.down
                .extend(out.to_us.into_iter().map(|line| (at_ms, line)));
        }
    }

    fn collect(&mut self) {
        let sent = lines_from(&mut self.us);
        if !sent.is_empty() {
            self.wrote_at_ms = self.now_ms;
            self.up.push_back((self.now_ms + self.latency_ms, sent));
        }
        while let Some(event) = self.us.poll_event() {
            match event {
                Event::SendConfirmed { id } => {
                    self.waiting.remove(&id);
                }
                // the slowest server says nothing for more than a minute after a few long lines
                Event::SendFailed {
                    id,
                    reason: SendFailure::Unanswered,
                } if self.server.kind.is_slowest() => {
                    self.waiting.remove(&id);
                }
                Event::SendFailed { id, reason } => {
                    panic!("{:?}: {id} failed: {reason:?}", self.server.kind);
                }
                Event::CaughtUp { .. } => {
                    assert_eq!(self.caught_up_at_ms, None, "it comes once");
                    self.caught_up_at_ms = Some(self.now_ms);
                }
                Event::LinkDead => panic!("{:?}: the link is dead", self.server.kind),
                Event::EncryptionChanged { state, .. } => {
                    self.is_encrypted = matches!(state, EncryptionState::Established { .. });
                }
                _ => {}
            }
        }
    }

    fn tell_bob(&mut self, line: &str) {
        let now = self.now();
        self.bob.handle_bytes(format!("{line}\r\n").as_bytes(), now);
        self.hear_bob();
    }

    /// Bob takes every offer, and the server passes on what he says to us.
    fn hear_bob(&mut self) {
        let now = self.now();
        while let Some(event) = self.bob.poll_event() {
            if let Event::EncryptionChanged {
                nick,
                state: EncryptionState::OfferReceived,
                safety_number: Some(safety_number),
            } = event
            {
                let action = EncryptionAction::Accept { safety_number };
                self.bob.send(Command::Encryption { nick, action }, now);
            }
        }
        let at_ms = self.now_ms + self.latency_ms;
        for line in lines_from(&mut self.bob) {
            let mut line = RawMessage::parse(&line).expect("the engine writes lines that parse");
            if line.is("PING") {
                let token = line.param(0).unwrap_or_default();
                self.tell_bob(&format!(":s PONG s :{token}"));
            } else if line.param(0) == Some("me") {
                line.source = Some(MessageSource::parse("bob!u@h"));
                self.down.push_back((at_ms, line.to_string()));
            }
        }
    }

    /// Wait until the server has everything.
    fn finish(&mut self) {
        self.run_until(1_000_000_000, |world| world.waiting.is_empty());
        assert_eq!(self.waiting, BTreeSet::new(), "these never ended");
    }
}

fn lines_from(client: &mut Client) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(line) = client.poll_transmit() {
        let line = String::from_utf8(line).expect("the engine writes text");
        lines.push(line.trim_end().to_owned());
    }
    lines
}

/// Text of this many bytes, with a space here and there.
fn words(bytes: usize) -> String {
    "seven letters and more "
        .chars()
        .cycle()
        .take(bytes)
        .collect()
}

fn step() -> impl Strategy<Value = Step> {
    let chat = 0..CHATS.len();
    let ms = prop::sample::select(vec![50, 500, 2_000, 5_000, 30_000]);
    prop_oneof![
        12 => (chat.clone(), 1..400_usize).prop_map(|(chat, bytes)| Step::Type { chat, bytes }),
        1 => (chat.clone(), 1..60_usize, 1..400_usize)
            .prop_map(|(chat, lines, bytes)| Step::Paste { chat, lines, bytes }),
        5 => ms.prop_map(|ms| Step::Wait { ms }),
        2 => chat.prop_map(|chat| Step::History { chat }),
        1 => (1..40_usize).prop_map(|people| Step::Profiles { people }),
        1 => (1..40_usize).prop_map(|channels| Step::Join { channels }),
        1 => (0..CHATS.len(), 1..40_usize).prop_map(|(chat, count)| Step::React { chat, count }),
        1 => (1..40_usize, 1..400_usize).prop_map(|(lines, bytes)| Step::Raw { lines, bytes }),
    ]
}

fn config() -> ProptestConfig {
    let chosen = ProptestConfig::default();
    ProptestConfig {
        cases: match std::env::var_os("PROPTEST_CASES") {
            None => 64,
            Some(_) => chosen.cases,
        },
        rng_seed: match chosen.rng_seed {
            RngSeed::Random => RngSeed::Fixed(0),
            seed @ RngSeed::Fixed(_) => seed,
        },
        failure_persistence: None,
        ..chosen
    }
}

proptest! {
    #![proptest_config(config())]
    #[test]
    fn no_server_disconnects_us_whatever_a_user_types(
        latency_ms in prop::sample::select(vec![0, 20, 400]),
        steps in vec(step(), 0..=80),
    ) {
        for kind in KINDS {
            let mut world = World::new(kind, latency_ms);
            world.encrypt();
            for step in &steps {
                world.take(*step);
            }
            world.finish();
        }
    }
}

#[test]
fn no_server_disconnects_us_however_long_a_text_is() {
    for kind in KINDS {
        for chat in [0, BOB] {
            let mut world = World::new(kind, 20);
            world.encrypt();
            world.say(chat, vec![words(400); 300].join("\n"));
            world.take(Step::History { chat });
            world.take(Step::Profiles { people: 100 });
            world.finish();
        }
    }
}

#[test]
fn no_server_disconnects_us_for_many_short_commands() {
    for kind in KINDS {
        for step in [
            Step::Join { channels: 200 },
            Step::React {
                chat: 0,
                count: 200,
            },
            Step::Raw {
                lines: 60,
                bytes: 400,
            },
        ] {
            let mut world = World::new(kind, 20);
            world.take(step);
            world.pass(5_000);
            // what the user says does not wait for all of them
            world.say(0, words(30));
            world.finish();
        }
    }
}

#[test]
fn no_server_disconnects_us_when_we_come_back_to_many_chats() {
    for kind in KINDS {
        for latency_ms in [0, 20, 400] {
            let mut world = World::new(kind, latency_ms);
            world.come_back_to(50);
            world.pass(5_000);
            world.say(0, words(30));
            world.finish();
            world.run_until(1_200_000, |world| world.caught_up_at_ms.is_some());
            assert!(world.caught_up_at_ms.is_some(), "{kind:?} is never done");
            world.pass(600_000);
        }
    }
}

#[test]
fn what_we_say_while_we_catch_up_goes_out_soon() {
    for kind in KINDS.into_iter().filter(|kind| !kind.is_slowest()) {
        for since_ms in [1_000, 3_000, 6_000, 12_000] {
            let mut world = World::new(kind, 20);
            world.come_back_to(12);
            world.pass(500);
            world.take(Step::History { chat: 0 });
            world.pass(since_ms - 500);
            let said_at_ms = world.now_ms;
            world.say(0, words(30));
            world.finish();
            let waited_ms = world.now_ms - said_at_ms;
            assert!(waited_ms < 2_500, "{kind:?} after {since_ms}: {waited_ms}");
        }
    }
}

#[test]
fn a_channel_we_leave_before_its_join_goes_out_stays_left() {
    let mut world = World::new(Kind::Ergo, 20);
    world.take(Step::Join { channels: 100 });
    world.pass(300_000);
    world.us.handle_disconnected();
    world.caught_up_at_ms = None;
    world.server.is_registered = false;
    let now = world.now();
    world.us.handle_connected(true, now);
    world.pass(40_000);
    world.ask(Command::Part {
        channel: "#room99".into(),
        reason: None,
    });
    world.pass(300_000);
    let is_held = |channel| {
        let channel = world.us.casemapping().fold(channel);
        world.us.model().channel(&channel).is_some()
    };
    assert!(is_held("#room98") && !is_held("#room99"));
}

#[test]
fn the_first_encrypted_texts_leave_at_once() {
    for kind in KINDS {
        if kind.echoes() {
            let mut world = World::new(kind, 20);
            world.encrypt();
            for _ in 0..3 {
                world.say(BOB, words(30));
                assert_eq!(world.wrote_at_ms, world.now_ms, "{kind:?}");
                world.pass(1_000);
            }
        }
    }
}
