//! The two clients, their links, and what can happen to them.

use crate::Habits;
use crate::host::Store;
use crate::server::{Said, Session};
use obby_client::{Client, Command, Config, Event, HistoryRange, Now, SendFailure, SendOptions};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const START_MS: u64 = 1_767_268_800_000;

/// The channels, then the people. The first two people run the engine, and the others only talk.
pub(crate) const NAMES: [&str; 7] = ["#one", "#two", "#three", "me", "bob", "amy", "zed"];
pub(crate) const CHANNELS: usize = 3;
pub(crate) const SEATS: usize = 2;

/// A chat as one person sees it: the channel, or who they talk to. It is a place in [`NAMES`].
pub(crate) type Chat = usize;

pub(crate) fn chat_of(name: &str) -> Option<Chat> {
    NAMES.iter().position(|known| *known == name)
}

/// Who sits in a seat.
pub(crate) fn person(seat: usize) -> Chat {
    CHANNELS + seat
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Step {
    /// Somebody without an engine talks.
    Say {
        from: Chat,
        to: Chat,
        wait: u64,
    },
    /// Somebody with an engine talks through another device.
    SayElsewhere {
        seat: usize,
        to: Chat,
    },
    Send {
        seat: usize,
        to: Chat,
        lines: usize,
    },
    /// The server reads this many lines of a seat.
    Up {
        seat: usize,
        lines: usize,
    },
    /// A seat reads this many lines of the server.
    Down {
        seat: usize,
        lines: usize,
    },
    Tick {
        ms: u64,
    },
    Drop {
        seat: usize,
    },
    Connect {
        seat: usize,
    },
    /// The app is killed and starts from its store.
    Restart {
        seat: usize,
    },
    /// A push brings one of the last messages for a seat.
    Push {
        seat: usize,
        back: usize,
    },
    /// Somebody writes a few messages while a seat is away, and a push brings the last one after
    /// this many lines of the next connection.
    PushOnReturn {
        seat: usize,
        from: Chat,
        lines: usize,
    },
    Read {
        seat: usize,
        chat: Chat,
    },
    ReadElsewhere {
        seat: usize,
        chat: Chat,
    },
    /// A push says how far the person read on another device.
    PushMarker {
        seat: usize,
        chat: Chat,
    },
    /// The app asks for the newest messages.
    Ask {
        seat: usize,
        chat: Chat,
        limit: u16,
    },
    /// The app fills a gap.
    Fill {
        seat: usize,
    },
    /// The server starts or stops taking messages in a channel.
    Mute {
        channel: Chat,
    },
    /// Everybody is connected and all lines arrive.
    Settle,
}

pub(crate) struct World {
    pub(crate) habits: Habits,
    pub(crate) now_ms: u64,
    monotonic_ms: u64,
    pub(crate) log: Vec<Said>,
    pub(crate) muted: BTreeSet<Chat>,
    pub(crate) markers: BTreeMap<(usize, Chat), u64>,
    pub(crate) seats: Vec<Seat>,
    next_id: u64,
}

pub(crate) struct Seat {
    pub(crate) client: Client,
    pub(crate) store: Store,
    is_up: bool,
    /// Lines on their way, which a dropped link loses.
    up: VecDeque<String>,
    pub(crate) down: VecDeque<String>,
    pub(crate) session: Session,
    /// The number of the first message this seat could have heard, for each chat.
    pub(crate) since: BTreeMap<Chat, usize>,
    /// How far the person read, on any device.
    pub(crate) read_ms: BTreeMap<Chat, u64>,
    pub(crate) sends: BTreeMap<u64, Sent>,
}

pub(crate) struct Sent {
    pub(crate) lines: Vec<String>,
    pub(crate) end: Option<Result<(), SendFailure>>,
}

impl Seat {
    fn new(seat: usize, habits: Habits) -> Self {
        Self {
            client: new_client(seat, habits),
            store: Store::default(),
            is_up: false,
            up: VecDeque::new(),
            down: VecDeque::new(),
            session: Session::default(),
            since: BTreeMap::new(),
            read_ms: BTreeMap::new(),
            sends: BTreeMap::new(),
        }
    }

    fn ended(&mut self, id: u64, end: Result<(), SendFailure>) {
        let sent = self.sends.get_mut(&id).expect("an id we gave");
        let before = sent.end.replace(end);
        assert_eq!(before, None, "{:?} ended twice", sent.lines);
    }
}

fn new_client(seat: usize, habits: Habits) -> Client {
    Client::new(Config {
        retention: habits.retention,
        ..Config::new(NAMES[person(seat)])
    })
}

impl World {
    pub(crate) fn new(habits: Habits) -> Self {
        let mut world = Self {
            habits,
            now_ms: START_MS,
            monotonic_ms: 0,
            log: Vec::new(),
            muted: BTreeSet::new(),
            markers: BTreeMap::new(),
            seats: (0..SEATS).map(|seat| Seat::new(seat, habits)).collect(),
            next_id: 0,
        };
        for seat in 0..SEATS {
            world.connect(seat);
            world.flow(seat);
            let now = world.now();
            for channel in &NAMES[..CHANNELS] {
                world.seats[seat].client.send(
                    Command::Join {
                        channel: (*channel).into(),
                        key: None,
                    },
                    now,
                );
            }
        }
        world.settle();
        if habits.is_primed {
            world.prime();
        }
        world
    }

    fn prime(&mut self) {
        let talk = |world: &mut Self, from, to| {
            world.pass(1_000);
            world.say(from, to);
        };
        for seat in 0..SEATS {
            for from in (CHANNELS..NAMES.len()).filter(|from| *from != person(seat)) {
                talk(self, from, person(seat));
            }
        }
        (0..CHANNELS).for_each(|channel| talk(self, NAMES.len() - 1, channel));
        self.settle();
        for seat in 0..SEATS {
            (0..NAMES.len()).for_each(|chat| self.read(seat, chat));
        }
        self.settle();
    }

    fn now(&self) -> Now {
        Now {
            monotonic_ms: self.monotonic_ms,
            unix_ms: self.now_ms.saturating_add_signed(self.habits.skew_ms),
        }
    }

    fn pass(&mut self, ms: u64) {
        self.now_ms += ms;
        self.monotonic_ms += ms;
    }

    pub(crate) fn take(&mut self, step: Step) {
        match step {
            Step::Say { from, to, wait } => {
                self.pass(wait);
                self.say(from, to);
            }
            Step::SayElsewhere { seat, to } => self.say(person(seat), to),
            Step::Send { seat, to, lines } => self.send(seat, to, lines),
            Step::Up { seat, lines } => (0..lines).for_each(|_| self.up(seat)),
            Step::Down { seat, lines } => (0..lines).for_each(|_| self.down(seat)),
            Step::Tick { ms } => self.tick(ms),
            Step::Drop { seat } => self.drop_link(seat),
            Step::Connect { seat } => self.connect(seat),
            Step::Restart { seat } => self.restart(seat),
            Step::Push { seat, back } => self.push(seat, self.pushed(seat, back)),
            Step::PushMarker { seat, chat } => self.push(seat, Some(self.marker_line(seat, chat))),
            Step::PushOnReturn { seat, from, lines } => {
                self.drop_link(seat);
                for _ in 0..3 {
                    self.pass(1_000);
                    self.say(from, person(seat));
                }
                self.connect(seat);
                self.drain(seat);
                for _ in 0..lines {
                    self.up(seat);
                    self.down(seat);
                }
                self.push(seat, self.pushed(seat, 0));
            }
            Step::Read { seat, chat } => self.read(seat, chat),
            Step::ReadElsewhere { seat, chat } => {
                if self.habits.markers && !self.seats[seat].since.is_empty() {
                    self.move_marker(seat, chat, self.now_ms);
                }
            }
            Step::Ask { seat, chat, limit } => {
                let (id, now) = (self.id(), self.now());
                let client = &mut self.seats[seat].client;
                client.send(
                    Command::History {
                        id,
                        target: NAMES[chat].into(),
                        range: HistoryRange::Latest,
                        limit,
                    },
                    now,
                );
            }
            Step::Fill { seat } => {
                let (id, now) = (self.id(), self.now());
                let Seat { client, store, .. } = &mut self.seats[seat];
                if let Some((name, range)) = store.gap() {
                    client.send(
                        Command::History {
                            id,
                            target: name,
                            range,
                            limit: 50,
                        },
                        now,
                    );
                }
            }
            Step::Mute { channel } => {
                if !self.muted.remove(&channel) {
                    self.muted.insert(channel);
                }
            }
            Step::Settle => self.settle(),
        }
        (0..SEATS).for_each(|seat| self.drain(seat));
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Words nobody said before, and sometimes the names of who reads them.
    fn words(&mut self, from: Chat, to: Chat) -> String {
        let id = self.id();
        let names = if id.is_multiple_of(3) { "me bob " } else { "" };
        format!("{names}{} to {} {id}", NAMES[from], NAMES[to])
    }

    fn say(&mut self, from: Chat, to: Chat) {
        let text = self.words(from, to);
        self.relay(from, to, text, None);
    }

    fn send(&mut self, seat: usize, to: Chat, lines: usize) {
        let lines: Vec<String> = (0..lines).map(|_| self.words(person(seat), to)).collect();
        let (id, now) = (self.id(), self.now());
        let text = lines.join("\n");
        let Seat { client, sends, .. } = &mut self.seats[seat];
        sends.insert(id, Sent { lines, end: None });
        client.send(
            Command::Send {
                id,
                target: NAMES[to].into(),
                text: text.into(),
                options: SendOptions::default(),
            },
            now,
        );
    }

    fn push(&mut self, seat: usize, line: Option<String>) {
        let now = self.now();
        if let Some(line) = line {
            let line = line.into();
            let client = &mut self.seats[seat].client;
            client.send(Command::ReadPushed { line }, now);
        }
    }

    fn read(&mut self, seat: usize, chat: Chat) {
        let now = self.now();
        let seat = &mut self.seats[seat];
        let held = seat.store.chats.get(NAMES[chat]);
        let times = held.map(|held| held.messages.iter().map(|message| message.key.time_ms));
        if let Some(newest_ms) = times.and_then(Iterator::max) {
            seat.client.send(
                Command::MarkRead {
                    target: NAMES[chat].into(),
                    at_ms: newest_ms,
                },
                now,
            );
            let read_ms = seat.read_ms.entry(chat).or_default();
            *read_ms = newest_ms.max(*read_ms);
        }
    }

    fn connect(&mut self, seat: usize) {
        let now = self.now();
        let seat = &mut self.seats[seat];
        if !seat.is_up {
            seat.is_up = true;
            seat.client.handle_connected(true, now);
        }
    }

    fn drop_link(&mut self, seat: usize) {
        let seat = &mut self.seats[seat];
        if seat.is_up {
            seat.is_up = false;
            seat.up.clear();
            seat.down.clear();
            seat.session = Session::default();
            seat.client.handle_disconnected();
        }
    }

    fn restart(&mut self, index: usize) {
        self.drain(index);
        self.drop_link(index);
        let seat = &mut self.seats[index];
        // an app marks what it never heard the end of as something that may not have arrived
        for sent in seat.sends.values_mut() {
            sent.end.get_or_insert(Err(SendFailure::Unanswered));
        }
        seat.client = new_client(index, self.habits);
        (seat.client).restore(seat.store.saved(), seat.store.caught_up_ms);
        for target in seat.client.targets() {
            if let Some(chat) = seat.store.chats.get_mut(&target.name) {
                chat.counts = (target.unread, target.mentions);
            }
        }
    }

    fn tick(&mut self, ms: u64) {
        self.pass(ms);
        for seat in 0..SEATS {
            let now = self.now();
            self.seats[seat].client.tick(now);
            self.drain(seat);
        }
    }

    /// Take everything the engine has for us, as one write to the store.
    fn drain(&mut self, index: usize) {
        let seat = &mut self.seats[index];
        while let Some(line) = seat.client.poll_transmit() {
            if seat.is_up {
                let line = String::from_utf8(line).expect("the engine writes text");
                seat.up.push_back(line);
            }
        }
        let (mut is_dead, mut has_news) = (false, false);
        while let Some(event) = seat.client.poll_event() {
            has_news = true;
            match event {
                Event::SendConfirmed { id } => seat.ended(id, Ok(())),
                Event::SendFailed { id, reason } => seat.ended(id, Err(reason)),
                Event::LinkDead => is_dead = true,
                event => seat.store.write(event),
            }
        }
        if is_dead {
            self.drop_link(index);
            self.drain(index);
        }
        if has_news {
            self.check(index);
        }
    }

    fn up(&mut self, seat: usize) {
        if let Some(line) = self.seats[seat].up.pop_front() {
            self.serve(seat, line.trim_end());
        }
    }

    fn down(&mut self, seat: usize) {
        if let Some(line) = self.seats[seat].down.pop_front() {
            let line = format!("{line}\r\n");
            let now = self.now();
            self.seats[seat].client.handle_bytes(line.as_bytes(), now);
            self.drain(seat);
        }
    }

    fn flow(&mut self, seat: usize) {
        self.drain(seat);
        while !self.seats[seat].up.is_empty() || !self.seats[seat].down.is_empty() {
            self.up(seat);
            self.down(seat);
        }
    }

    /// Long enough for every line the engine holds back, and for every deadline.
    pub(crate) fn settle(&mut self) {
        for _ in 0..45 {
            for seat in 0..SEATS {
                self.connect(seat);
                self.flow(seat);
            }
            self.tick(1_000);
        }
        (0..SEATS).for_each(|seat| self.flow(seat));
        (0..SEATS).for_each(|seat| self.check_settled(seat));
    }
}
