//! The people, what each of them knows, and the network between them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use obby_client::{
    ChatMessage, Client, Command, Config, ConnectionPhase, EncryptedFile, EncryptionAction,
    EncryptionState, Event, MessageEncryption, MessageKey, Now, SavedKeys, SendKind, SendOptions,
};
use obby_proto::{MessageSource, MessageTag, RawMessage};

const TAG: &str = "+obby.world/e2ee";
const PEOPLE: usize = 3;

/// Says which text a raw line has, since it takes turns with the messages of its person. An
/// encrypted line keeps this tag.
const RAW: &str = "+draft/reply";

/// A state and the number shown beside it.
type Shown = (EncryptionState, Option<String>);

/// One text somebody said.
struct Said {
    by: usize,
    /// The number shown for the reader when it left, and the writer's own.
    keys: Option<(Option<String>, Option<String>)>,
    /// Who got a line of it, and how many unreadable messages they had seen before.
    reached: Vec<(usize, usize)>,
    is_read: bool,
    /// How many of its lines the network may still lose before it is gone without a trace.
    lines: usize,
    /// Somebody read it, it came back, or the network lost it where nobody can tell.
    is_settled: bool,
}

struct Person {
    client: Client,
    seed: u8,
    is_online: bool,
    /// The nick the server knows.
    nick: String,
    /// What this client wrote and the server has not read, with the text it carries.
    up: Vec<(RawMessage, Option<usize>)>,
    /// What the server wrote and this client has not read.
    down: Vec<(String, Option<usize>)>,
    /// The texts whose turn has not come, and how many lines each still takes.
    queued: VecDeque<(usize, usize)>,
    shown: BTreeMap<String, Shown>,
    /// What was on screen a while ago, for a click that comes too late.
    glanced: BTreeMap<String, Shown>,
    /// Who the user encrypts with, by the user's own actions.
    protected: BTreeSet<String>,
    verified: BTreeSet<String>,
    /// The keys are broken, so nobody may get plain text.
    is_broken: bool,
    saved: Vec<SavedKeys>,
    seen: BTreeSet<MessageKey>,
    unreadable: usize,
    /// How many rows the last page of history had.
    page_rows: usize,
}

pub(crate) struct World {
    seed: u64,
    steps: usize,
    random: u64,
    names: [&'static str; 6],
    has_echo: bool,
    /// Drops, forged lines, replays and settings. Without them rule C has no way out.
    is_hostile: bool,
    people: Vec<Person>,
    said: Vec<Said>,
    /// Every frame the server saw, to play back.
    frames: Vec<String>,
    /// Every line of text the server relayed, for the history.
    log: Vec<(RawMessage, Option<usize>)>,
    now_ms: u64,
}

impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            println!("SEED={} SEEDS=1 STEPS={}", self.seed, self.steps);
        }
    }
}

fn hides_nothing(printed: &str) {
    assert!(!printed.contains("secret-"), "D: {printed}");
}

/// Which text a message holds, wherever it holds it.
fn text_in(message: &ChatMessage) -> Option<usize> {
    let url = match &message.encryption {
        Some(MessageEncryption::File { file }) => &file.url,
        _ => "",
    };
    [&message.text, url].into_iter().find_map(private_text_in)
}

fn private_text_in(text: &str) -> Option<usize> {
    let (_, rest) = text.split_once("secret-")?;
    rest.split('-').next()?.parse().ok()
}

// the people
impl World {
    pub(crate) fn new(seed: u64) -> Self {
        let names = if seed.is_multiple_of(4) {
            // one name under `rfc1459`
            ["alice", "bob[", "bob{", "carol", "dave", "erin"]
        } else {
            ["alice", "bob", "carol", "dave", "erin", "frank"]
        };
        let person = |(nick, seed): (&&str, u8)| Person {
            client: Client::new(Config::new(*nick)),
            seed,
            is_online: false,
            nick: (*nick).to_owned(),
            up: Vec::new(),
            down: Vec::new(),
            queued: VecDeque::new(),
            shown: BTreeMap::new(),
            glanced: BTreeMap::new(),
            protected: BTreeSet::new(),
            verified: BTreeSet::new(),
            is_broken: false,
            saved: Vec::new(),
            seen: BTreeSet::new(),
            unreadable: 0,
            page_rows: 0,
        };
        let mut world = Self {
            seed,
            steps: 0,
            random: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            names,
            has_echo: !seed.is_multiple_of(3),
            is_hostile: seed.is_multiple_of(2),
            people: names.iter().zip(1..).take(PEOPLE).map(person).collect(),
            said: Vec::new(),
            frames: Vec::new(),
            log: Vec::new(),
            now_ms: 1_000,
        };
        for me in 0..PEOPLE {
            world.load(me, SavedKeys::default());
            world.connect(me);
        }
        world
    }

    fn below(&mut self, n: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        let high = self.random.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33;
        usize::try_from(high).unwrap_or_default() % n
    }

    /// Let one random thing happen.
    pub(crate) fn step(&mut self) {
        self.steps += 1;
        let me = self.below(PEOPLE);
        let nth = self.below(5);
        match self.below(if self.is_hostile { 100 } else { 80 }) {
            0..=20 => self.decide(me),
            21..=35 => self.say(me),
            36..=47 => self.relay(me),
            48..=55 => self.deliver(me, nth / 3 * nth),
            56..=65 => self.quiet(),
            66 => self.repeat(me, nth),
            67..=68 => self.rename(me),
            69..=72 => {
                let ms = [500, 5_000, 21_000, 61_000][nth % 4];
                self.tick(ms);
            }
            73 => self.disconnect(me),
            74..=75 => self.connect(me),
            76 => self.restart(me),
            77 => {
                let saved = &self.people[me].saved;
                let earlier = saved[saved.len().saturating_sub(nth + 1)].clone();
                self.load(me, earlier);
            }
            78..=79 => self.history(me, nth + 1),
            80..=85 => self.lose(me, nth),
            86..=93 => self.replay(me),
            94..=95 => self.forge_rename(me),
            96..=97 => self.state_a_setting(me, nth),
            98 => self.load(me, SavedKeys::malformed()),
            _ => {
                self.people[me].is_broken = false;
                self.command(me, Command::ResetEncryptionIdentity);
            }
        }
    }

    /// Somebody this person may talk to, mostly one of the two it knows best.
    fn somebody(&mut self, me: usize) -> Option<String> {
        let other = match self.below(8) {
            0 => self.names[self.below(6)].to_owned(),
            1 => self.people[(me + 2) % PEOPLE].nick.clone(),
            _ => self.people[usize::from(me == 0)].nick.clone(),
        };
        (other != self.people[me].nick).then_some(other)
    }

    fn command(&mut self, me: usize, command: Command) {
        let now = self.now();
        self.people[me].client.send(command, now);
        self.settle(me);
    }

    /// What this person sees of a chat. A server may take two spellings for one person, and then
    /// the one the user encrypts with counts.
    fn shown(&self, me: usize, nick: &str) -> Option<&Shown> {
        let person = &self.people[me];
        let folds = person.client.casemapping();
        let same = person
            .shown
            .iter()
            .filter(|(other, _)| folds.eq(other, nick));
        same.max_by_key(|(other, _)| (person.protected.contains(*other), *other == nick))
            .map(|(_, shown)| shown)
    }

    /// The user decides something about a chat, at times with a number that is off the screen.
    fn decide(&mut self, me: usize) {
        let Some(nick) = self.somebody(me) else {
            return;
        };
        if self.below(9) == 0 {
            self.people[me].glanced = self.people[me].shown.clone();
        }
        let is_late = self.below(4) == 0;
        let person = &self.people[me];
        let screen = if is_late {
            &person.glanced
        } else {
            &person.shown
        };
        let number = screen.get(&nick).and_then(|(_, number)| number.clone());
        let safety_number = number.unwrap_or_default();
        let now = self.shown(me, &nick).cloned();
        let (state, number) = now.unwrap_or((EncryptionState::None, None));
        let is_shown = number.is_some_and(|number| number == safety_number);
        let is_offered = state == EncryptionState::OfferReceived;
        let is_reviewed = matches!(state, EncryptionState::KeyChanged { .. });
        // a click changes nothing when its number is off the screen, or when it has none and an
        // offer waits for one
        let mut must_stay = !is_shown;
        let mut protects = None;
        let action = match self.below(20) {
            0..=6 => {
                must_stay = is_offered;
                protects = (!is_reviewed && !is_offered).then_some(true);
                EncryptionAction::Start
            }
            7..=13 => {
                protects = (is_offered && is_shown).then_some(true);
                EncryptionAction::Accept { safety_number }
            }
            14..=15 => EncryptionAction::TrustNewKey { safety_number },
            16..=17 => {
                self.people[me].verified.insert(safety_number.clone());
                EncryptionAction::MarkVerified { safety_number }
            }
            18 => {
                must_stay = false;
                EncryptionAction::Reject
            }
            _ => {
                must_stay = false;
                protects = Some(false);
                EncryptionAction::End
            }
        };
        let person = &mut self.people[me];
        // two spellings of one name are one chat, which goes by the name that came first
        let folds = person.client.casemapping();
        let same = person.protected.iter().find(|other| folds.eq(other, &nick));
        let chat = person
            .protected
            .get(&nick)
            .or(same)
            .unwrap_or(&nick)
            .clone();
        match protects.filter(|_| !person.is_broken) {
            Some(true) => drop(person.protected.insert(chat)),
            Some(false) => drop(person.protected.remove(&chat)),
            None => {}
        }
        let before = self.shown(me, &nick).cloned();
        let chat = nick.clone();
        self.command(me, Command::Encryption { nick, action });
        let is_same = self.shown(me, &chat) == before.as_ref();
        assert!(is_same || !must_stay, "B: a stale click changed {chat}");
    }

    fn say(&mut self, me: usize) {
        let Some(mut target) = self.somebody(me) else {
            return;
        };
        let id = self.said.len();
        let person = &self.people[me];
        let is_private = person.protected.contains(&target) || person.is_broken;
        let word = if is_private { "secret" } else { "public" };
        let mut text = format!("{word}-{id}-");
        self.said.push(Said {
            by: me,
            keys: None,
            reached: Vec::new(),
            is_read: false,
            lines: 1,
            is_settled: !is_private,
        });
        let mut options = SendOptions::default();
        let mut lines = 1;
        match self.below(10) {
            0 => options.kind = SendKind::Notice,
            1 => options.kind = SendKind::Action,
            2 => target.push_str("!u@h"),
            3 | 4 => {
                let line = format!("@{RAW}={id} PRIVMSG {target} :{text}").into();
                let now = self.now();
                let client = &mut self.people[me].client;
                // a raw line without a connection is refused
                self.said[id].is_settled |= client.phase() == ConnectionPhase::Disconnected;
                client.send(Command::SendRawLine { line }, now);
                self.settle(me);
                let said = &self.said[id];
                assert!(said.is_settled || said.keys.is_some(), "C: {id} never left");
                return;
            }
            5 => {
                // long enough to take two lines
                let url = format!("https://files.example/{text}{}", "x".repeat(500));
                text.clear();
                lines = 2;
                self.said[id].lines = lines;
                options.file = Some(EncryptedFile {
                    url,
                    key: "key".into(),
                    nonce: "nonce".to_owned(),
                    mime: "image/png".to_owned(),
                    name: "photo.png".to_owned(),
                    size: 7,
                });
            }
            _ => {}
        }
        self.people[me].queued.push_back((id, lines));
        let now = self.now();
        self.people[me].client.send(
            Command::Send {
                id: id as u64,
                target,
                text: text.into(),
                options,
            },
            now,
        );
        self.settle(me);
    }

    /// Read everything a client has to say, and hold it against the rules.
    fn settle(&mut self, me: usize) {
        let mut is_any_raw = false;
        while let Some(event) = self.people[me].client.poll_event() {
            hides_nothing(&format!("{event:?}"));
            self.hear(me, event);
        }
        let person = &mut self.people[me];
        let chats = person.client.model().conversations();
        let rows = chats.flat_map(|(_, chat)| chat.log.iter());
        let is_new = |row: &&ChatMessage| person.seen.insert(row.key);
        let new: Vec<ChatMessage> = rows.filter(is_new).cloned().collect();
        for message in new {
            self.look_at(me, &message);
        }
        while let Some(bytes) = self.people[me].client.poll_transmit() {
            let line = String::from_utf8(bytes).expect("text");
            assert!(!line.contains("secret-"), "A: {line}");
            let line = RawMessage::parse(line.trim_end()).expect("a line");
            let raw = line.tag(RAW).and_then(|id| id.parse().ok());
            is_any_raw |= raw.is_some();
            let said = (line.is("PRIVMSG") || line.is("NOTICE"))
                .then(|| raw.or_else(|| self.next_queued(me)))
                .flatten();
            if let Some(id) = said.filter(|_| line.tag(TAG).is_some()) {
                let target = line.param(0).unwrap_or_default();
                let shown = self.shown(me, target.split('!').next().unwrap_or_default());
                let Some((EncryptionState::Established { peer_closed, .. }, number)) = shown else {
                    panic!("B: text {id} went into a chat that shows {shown:?}");
                };
                assert!(!peer_closed, "B: text {id} went into a session they closed");
                let ours = self.people[me].client.safety_number();
                self.said[id].keys = Some((number.clone(), ours));
            }
            if self.people[me].is_online {
                self.people[me].up.push((line, said));
            }
        }
        // the engine shows a raw line once we took it
        if is_any_raw {
            self.settle(me);
        }
    }

    fn next_queued(&mut self, me: usize) -> Option<usize> {
        let queued = &mut self.people[me].queued;
        let (id, lines) = queued.front_mut()?;
        let id = *id;
        *lines -= 1;
        if *lines == 0 {
            queued.pop_front();
        }
        Some(id)
    }

    fn hear(&mut self, me: usize, event: Event) {
        let person = &mut self.people[me];
        match event {
            Event::EncryptionChanged {
                nick,
                state,
                safety_number,
            } => {
                let is_verified =
                    matches!(state, EncryptionState::Established { verified, .. } if verified);
                let is_compared = safety_number
                    .as_ref()
                    .is_some_and(|number| person.verified.contains(number));
                assert!(!is_verified || is_compared, "B: nobody compared {nick}");
                if state == EncryptionState::None && safety_number.is_none() {
                    person.shown.remove(&nick);
                } else {
                    person.shown.insert(nick, (state, safety_number));
                }
            }
            Event::KeysRejected { .. } => person.is_broken = true,
            Event::KeysChanged { saved } => {
                hides_nothing(&serde_json::to_string(&saved).expect("json"));
                person.saved.push(saved);
            }
            Event::SendFailed { id, .. } => {
                let id = usize::try_from(id).expect("an id of ours");
                person.queued.retain(|(queued, _)| *queued != id);
                self.said[id].is_settled = true;
            }
            Event::MessageWithheld { text, .. } => {
                if let Some(id) = private_text_in(text.expose()) {
                    self.said[id].is_settled = true;
                }
            }
            Event::HistoryPage { messages, .. } => person.page_rows = messages.len(),
            _ => {}
        }
    }

    /// Hold a message that just appeared against the rules.
    fn look_at(&mut self, me: usize, message: &ChatMessage) {
        let from = message.sender.as_str();
        let person = &mut self.people[me];
        if message.encryption == Some(MessageEncryption::Unreadable) {
            person.unreadable += 1;
        }
        if message.text.contains("public-") && !message.own && person.protected.contains(from) {
            let is_marked = matches!(
                message.encryption,
                Some(MessageEncryption::Unprotected | MessageEncryption::Encrypted)
            );
            assert!(is_marked, "plain text from {from} looks like any other");
        }
        let Some(id) = text_in(message) else { return };
        assert_ne!(message.encryption, Some(MessageEncryption::Unprotected));
        if message.own {
            assert_eq!(self.said[id].by, me, "somebody else's text shows as ours");
            return;
        }
        let known = match self.shown(me, from) {
            Some((
                EncryptionState::KeyChanged {
                    previous_safety_number,
                },
                _,
            )) => previous_safety_number.clone(),
            shown => shown.and_then(|(_, number)| number.clone()),
        };
        let keys = Some((self.people[me].client.safety_number(), known));
        assert_eq!(self.said[id].keys, keys, "B: {id} was read by another key");
        self.said[id].is_read = true;
        self.said[id].is_settled = true;
    }
}

// the network
impl World {
    fn receive(&mut self, me: usize, lines: &str) {
        let now = self.now();
        self.people[me].client.handle_bytes(lines.as_bytes(), now);
        self.settle(me);
    }

    fn load(&mut self, me: usize, saved: SavedKeys) {
        let person = &mut self.people[me];
        person.is_broken = saved == SavedKeys::malformed();
        if !person.is_broken {
            let encrypted = saved.peers.iter().filter(|peer| peer.encrypted);
            let nicks = encrypted.map(|peer| peer.nick.clone());
            person.protected.extend(nicks);
            person.saved.push(saved.clone());
        }
        person.client.load_keys(saved);
        self.settle(me);
    }

    fn seed(&mut self, me: usize) {
        let person = &mut self.people[me];
        person.seed = person.seed.wrapping_add(17);
        person.client.seed_random([person.seed; 32]);
    }

    fn connect(&mut self, me: usize) {
        if self.people[me].is_online {
            return;
        }
        self.seed(me);
        let caps = if self.has_echo {
            "message-tags echo-message labeled-response batch server-time"
        } else {
            "message-tags batch server-time"
        };
        // a server that takes two nicks for one must not take us for one of them
        let is_loose = self.is_hostile && me == 0 && self.below(3) == 0;
        let casemapping = if is_loose { "rfc1459" } else { "ascii" };
        let now = self.now();
        let person = &mut self.people[me];
        person.client.handle_connected(true, now);
        person.is_online = true;
        let nick = person.nick.clone();
        self.receive(
            me,
            &format!(
                ":srv CAP * LS :{caps}\r\n:srv CAP {nick} ACK :{caps}\r\n:srv 001 {nick} :hi\r\n\
                 :srv 005 {nick} CHANTYPES=# CASEMAPPING={casemapping} CLIENTTAGDENY= :are supported\r\n"
            ),
        );
    }

    fn disconnect(&mut self, me: usize) {
        if !self.people[me].is_online {
            return;
        }
        let person = &mut self.people[me];
        person.is_online = false;
        let unread = std::mem::take(&mut person.up);
        let lost = std::mem::take(&mut person.down);
        for (_, id) in lost {
            self.lost(id);
        }
        // without an echo nothing tells a client what the server never read
        if !self.has_echo {
            for (_, id) in unread {
                self.lost(id);
            }
        }
        self.people[me].client.handle_disconnected();
        self.settle(me);
    }

    fn restart(&mut self, me: usize) {
        self.disconnect(me);
        // half a message lives in memory alone
        for said in &mut self.said {
            said.is_settled |= said.reached.iter().any(|(who, _)| *who == me);
        }
        let person = &mut self.people[me];
        person.client = Client::new(Config::new(person.nick.clone()));
        person.shown.clear();
        person.glanced.clear();
        person.seen.clear();
        person.protected.clear();
        let saved = person.saved.last().cloned().expect("loaded once");
        self.seed(me);
        self.load(me, saved);
        self.connect(me);
    }

    fn holder(&self, target: &str) -> Option<usize> {
        let nick = target.split('!').next();
        let is_it = |person: &Person| person.is_online && Some(person.nick.as_str()) == nick;
        self.people.iter().position(is_it)
    }

    /// The server reads everything this client wrote.
    fn relay(&mut self, me: usize) {
        for (mut line, said) in std::mem::take(&mut self.people[me].up) {
            let nick = self.people[me].nick.clone();
            let target = line.param(0).unwrap_or_default().to_owned();
            if line.is("PING") {
                let pong = format!(":srv PONG srv :{target}");
                self.people[me].down.push((pong, None));
            }
            if !["PRIVMSG", "NOTICE", "TAGMSG"].contains(&line.command.as_str()) {
                continue;
            }
            let Some(holder) = self.holder(&target).filter(|holder| *holder != me) else {
                let missing = format!(":srv 401 {nick} {target} :No such nick");
                self.people[me].down.push((missing, None));
                if let Some(id) = said {
                    self.said[id].is_settled = true;
                }
                continue;
            };
            self.frames.extend(line.tag(TAG).map(str::to_owned));
            let msgid = format!("m{}", self.frames.len() + self.log.len());
            line.source = Some(MessageSource::parse(&format!("{nick}!u@h")));
            line.tags.set(MessageTag::new("msgid", msgid));
            let echo = line.to_string();
            line.tags.remove("label");
            self.people[holder].down.push((line.to_string(), said));
            if self.has_echo {
                self.people[me].down.push((echo, None));
            }
            if line.is("PRIVMSG") {
                self.log.push((line, said));
            }
        }
    }

    fn feed(&mut self, me: usize, (line, said): &(String, Option<usize>)) {
        let person = &mut self.people[me];
        if let Some(id) = said {
            let before = person.unreadable;
            self.said[*id].reached.push((me, before));
        }
        // a rename takes the protection along, and leaves it where it was
        let parsed = RawMessage::parse(line).expect("a line");
        if let (true, Some(from), Some(to)) = (parsed.is("NICK"), &parsed.source, parsed.param(0))
            && from.name != person.client.nick()
            && person.protected.contains(&from.name)
            && !person.client.casemapping().eq(&from.name, to)
        {
            person.protected.insert(to.to_owned());
        }
        self.receive(me, &format!("{line}\r\n"));
    }

    fn deliver(&mut self, me: usize, nth: usize) {
        if nth < self.people[me].down.len() {
            let waiting = self.people[me].down.remove(nth);
            self.feed(me, &waiting);
        }
    }

    fn repeat(&mut self, me: usize, nth: usize) {
        if let Some(waiting) = self.people[me].down.get(nth).cloned() {
            self.feed(me, &waiting);
        }
    }

    fn lose(&mut self, me: usize, nth: usize) {
        if nth < self.people[me].down.len() {
            let (_, said) = self.people[me].down.remove(nth);
            self.lost(said);
        }
    }

    /// Nobody can tell that a text is missing when all of it is.
    fn lost(&mut self, said: Option<usize>) {
        if let Some(id) = said {
            let said = &mut self.said[id];
            said.lines = said.lines.saturating_sub(1);
            said.is_settled |= said.lines == 0;
        }
    }

    /// Everybody reads everything there is.
    fn quiet(&mut self) {
        for me in (0..PEOPLE).cycle().take(3 * PEOPLE) {
            self.relay(me);
            for other in 0..PEOPLE {
                while !self.people[other].down.is_empty() {
                    self.deliver(other, 0);
                }
            }
        }
    }

    fn now(&self) -> Now {
        Now {
            monotonic_ms: self.now_ms,
            unix_ms: 1_788_688_800_000 + self.now_ms,
        }
    }

    fn tick(&mut self, ms: u64) {
        self.now_ms += ms;
        for me in 0..PEOPLE {
            let now = self.now();
            self.people[me].client.tick(now);
            let next = self.people[me].client.poll_timeout();
            let is_later = next.is_none_or(|due_ms| due_ms > self.now_ms);
            assert!(is_later, "the engine wakes the host without end");
            self.settle(me);
        }
    }

    fn rename(&mut self, me: usize) {
        let into = self.names[self.below(6)];
        let is_taken = self.people.iter().any(|person| person.nick == into);
        // the two names that fold together stay with the people who had them
        let is_twin = |nick: &str| nick.len() == 4 && nick.starts_with("bob");
        if is_taken || is_twin(into) != is_twin(&self.people[me].nick) || !self.people[me].is_online
        {
            return;
        }
        let is_seen = self.below(3) != 0;
        let from = std::mem::replace(&mut self.people[me].nick, into.to_owned());
        let line = format!(":{from}!u@h NICK {into}");
        for (other, person) in self.people.iter_mut().enumerate() {
            if person.is_online && (is_seen || other == me) {
                person.down.push((line.clone(), None));
            }
        }
    }

    /// The last texts between two people, which can start in the middle of one.
    fn history(&mut self, me: usize, count: usize) {
        let ours = self.people[me].nick.clone();
        let Some(with) = self.somebody(me).filter(|_| self.people[me].is_online) else {
            return;
        };
        let is_theirs = |(line, _): &&(RawMessage, Option<usize>)| {
            let from = line.source.as_ref().map(|source| source.name.as_str());
            (from, line.param(0)) == (Some(&with), Some(&ours))
        };
        let page = self.log.iter().rev().filter(is_theirs).take(count);
        let page: Vec<_> = page.cloned().collect();
        let (is_empty, before) = (page.is_empty(), self.people[me].unreadable);
        let mut lines = format!(":srv BATCH +h chathistory {with}\r\n");
        for (mut line, said) in page.into_iter().rev() {
            if let Some(id) = said {
                self.said[id].reached.push((me, before));
            }
            line.tags.set(MessageTag::new("batch", "h"));
            lines += &line.to_string();
            lines += "\r\n";
        }
        lines.push_str(":srv BATCH -h\r\n");
        self.receive(me, &lines);
        let rows = self.people[me].page_rows;
        assert!(is_empty || rows > 0, "C: a page of history lost its texts");
    }

    /// Play an old frame back under any name.
    fn replay(&mut self, me: usize) {
        if self.frames.is_empty() || !self.people[me].is_online {
            return;
        }
        let nth = self.below(self.frames.len());
        let value = self.frames[nth].clone();
        let (from, nick) = (self.names[self.below(6)], self.people[me].nick.clone());
        let body = ["TAGMSG", "TAGMSG", "PRIVMSG"][self.below(3)];
        let marker = if body == "PRIVMSG" { " :?obe2ee:" } else { "" };
        self.receive(
            me,
            &format!("@{TAG}={value} :{from}!u@h {body} {nick}{marker}\r\n"),
        );
    }

    fn forge_rename(&mut self, me: usize) {
        let (from, into) = (self.names[self.below(6)], self.names[self.below(6)]);
        let ours = self.people[me].client.nick();
        if self.people[me].is_online && from != into && from != ours && into != ours {
            self.feed(me, &(format!(":{from}!u@h NICK {into}"), None));
        }
    }

    fn state_a_setting(&mut self, me: usize, nth: usize) {
        if self.people[me].is_online {
            let setting = [
                "CASEMAPPING=rfc1459",
                "CASEMAPPING=ascii",
                "CHANTYPES=#abc",
                "STATUSMSG=abc@",
                "CLIENTTAGDENY=*",
            ][nth];
            let nick = self.people[me].nick.clone();
            self.receive(me, &format!(":srv 005 {nick} {setting} :are supported\r\n"));
        }
    }

    /// Let everything arrive and every wait run out, then ask what became of each text. Says how
    /// many private ones got a reader.
    pub(crate) fn finish(mut self) -> usize {
        for me in 0..PEOPLE {
            self.connect(me);
        }
        for _ in 0..12 {
            self.quiet();
            self.tick(31_000);
        }
        for person in &self.people {
            hides_nothing(&format!("{:?}", person.client));
        }
        for (id, said) in self.said.iter().enumerate() {
            let is_told = |(who, before): &(usize, usize)| self.people[*who].unreadable > *before;
            let is_accounted_for = said.is_settled || said.reached.iter().any(is_told);
            assert!(is_accounted_for, "C: text {id} of {} vanished", said.by);
        }
        self.said.iter().filter(|said| said.is_read).count()
    }
}
