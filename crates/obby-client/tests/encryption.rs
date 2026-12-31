//! Two whole clients on one small server, encrypting to each other.
//!
//! What matters here is what crosses the wire, so every test that expects a refusal reads all the
//! bytes a client sent and looks for the text it must not have sent.
#![cfg(feature = "e2ee")]

use obby_client::{
    ChatMessage, Client, Command, Config, ConnectionPhase, EncryptedFile, EncryptionAction,
    EncryptionProblem, EncryptionState, Event, KeysProblem, MessageEncryption, ModelChange, Now,
    Refusal, SavedKeys, Secret, SendFailure, SendKind, SendOptions, TypingState, WithheldReason,
    decrypt_file,
};
use obby_proto::{MessageSource, MessageTag, RawMessage};

const SECRET: &str = "the text nobody else may read";
const ECHO: &str = "message-tags echo-message labeled-response batch server-time";
const NO_ECHO: &str = "message-tags batch server-time";

struct Person {
    client: Client,
    nick: String,
    events: Vec<Event>,
    /// Every line this person ever sent.
    sent: Vec<String>,
    saved: Option<SavedKeys>,
    now_ms: u64,
    /// How many messages this person sent, which is the id of the last one.
    said: u64,
}

impl Person {
    fn new(nick: &str, seed: u8, keys: SavedKeys) -> Self {
        let mut person = Self::unloaded(nick, seed);
        person.client.load_keys(keys);
        person.collect();
        person
    }

    fn unloaded(nick: &str, seed: u8) -> Self {
        let mut client = Client::new(Config::new(nick));
        client.seed_random([seed; 32]);
        Self {
            client,
            nick: nick.to_owned(),
            events: Vec::new(),
            sent: Vec::new(),
            saved: None,
            now_ms: 0,
            said: 0,
        }
    }

    fn feed(&mut self, line: &str) {
        self.client
            .handle_bytes(format!("{line}\r\n").as_bytes(), self.now());
        self.collect();
    }

    /// Read what a server that leaves out the frames pushes of a line.
    fn read_pushed(&mut self, from: &str, line: &RawMessage, msgid: usize) {
        self.push(line, from, Some(msgid));
    }

    fn push(&mut self, line: &RawMessage, from: &str, msgid: Option<usize>) {
        let mut pushed = RawMessage::new(&line.command, line.params.clone());
        pushed.source = Some(MessageSource::parse(&format!("{from}!u@h")));
        let time = obby_proto::format_server_time(self.now().unix_ms);
        pushed.tags.set(MessageTag::new("time", time));
        if let Some(msgid) = msgid {
            pushed
                .tags
                .set(MessageTag::new("msgid", format!("m{msgid}")));
        }
        let line = pushed.to_string().into();
        self.client.send(Command::ReadPushed { line }, self.now());
        self.collect();
    }

    fn wait(&mut self, ms: u64) {
        self.now_ms += ms;
        self.client.tick(self.now());
        self.collect();
    }

    fn now(&self) -> Now {
        Now {
            monotonic_ms: self.now_ms,
            unix_ms: 1_788_688_800_000,
        }
    }

    /// Let the pacing of long texts run, and nothing that waits for longer. Says whether it did.
    fn catch_up(&mut self) -> bool {
        let is_soon = |due_ms: &u64| *due_ms <= self.now_ms + 11_000;
        let due_ms = self.client.poll_timeout().filter(is_soon);
        if let Some(due_ms) = due_ms {
            self.wait(due_ms.saturating_sub(self.now_ms));
        }
        due_ms.is_some()
    }

    fn collect(&mut self) {
        while let Some(event) = self.client.poll_event() {
            if let Event::KeysChanged { saved } = &event {
                self.saved = Some(saved.clone());
            }
            self.events.push(event);
        }
    }

    fn take_lines(&mut self) -> Vec<RawMessage> {
        let mut lines = Vec::new();
        while let Some(bytes) = self.client.poll_transmit() {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            for line in text.lines() {
                self.sent.push(line.to_owned());
                lines.extend(RawMessage::parse(line));
            }
        }
        lines
    }

    fn connect(&mut self, caps: &str) {
        self.connect_with(caps, "ascii");
    }

    fn connect_with(&mut self, caps: &str, casemapping: &str) {
        self.client.handle_connected(true, self.now());
        self.take_lines();
        let nick = self.nick.clone();
        self.feed(&format!(":srv CAP * LS :{caps}"));
        self.feed(&format!(":srv CAP {nick} ACK :{caps}"));
        self.feed(&format!(":srv 001 {nick} :hi"));
        self.feed(&format!(
            ":srv 005 {nick} CHANTYPES=# CASEMAPPING={casemapping} STATUSMSG=~&@%+ :are supported"
        ));
        self.collect();
    }

    fn act(&mut self, nick: &str, action: EncryptionAction) {
        self.client.send(
            Command::Encryption {
                nick: nick.to_owned(),
                action,
            },
            self.now(),
        );
        self.collect();
    }

    fn send_file(&mut self, nick: &str, file: EncryptedFile, caption: &str) {
        let options = SendOptions {
            file: Some(file),
            ..SendOptions::default()
        };
        self.send(nick, caption, options);
    }

    /// The number on screen.
    fn shown(&self) -> String {
        let shown = self.events.iter().rev().find_map(|event| match event {
            Event::EncryptionChanged { safety_number, .. } => safety_number.clone(),
            _ => None,
        });
        shown.unwrap_or_default()
    }

    /// Accept the offer whose number is on screen.
    fn accept(&mut self, nick: &str) {
        let safety_number = self.shown();
        self.act(nick, EncryptionAction::Accept { safety_number });
    }

    fn say(&mut self, nick: &str, text: &str) {
        self.send(nick, text, SendOptions::default());
    }

    fn act_out(&mut self, nick: &str, text: &str) {
        self.send(nick, text, of_kind(SendKind::Action));
    }

    /// Each message gets the next id.
    fn send(&mut self, nick: &str, text: &str, options: SendOptions) {
        self.said += 1;
        self.client.send(
            Command::Send {
                id: self.said,
                target: nick.into(),
                text: text.into(),
                options,
            },
            self.now(),
        );
        self.collect();
    }

    fn write(&mut self, line: impl Into<Secret>) {
        self.client
            .send(Command::SendRawLine { line: line.into() }, self.now());
        self.collect();
    }

    /// How each message ended, with nothing for one that arrived.
    fn endings(&self) -> Vec<(u64, Option<SendFailure>)> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::SendConfirmed { id } => Some((*id, None)),
                Event::SendFailed { id, reason } => Some((*id, Some(reason.clone()))),
                _ => None,
            })
            .collect()
    }

    fn assert_all_arrived(&self) {
        let arrived: Vec<_> = (1..=self.said).map(|id| (id, None)).collect();
        assert_eq!(self.endings(), arrived);
        assert_eq!(self.handed_back(), []);
    }

    /// Why each message that stayed here did.
    fn refusals(&self) -> Vec<WithheldReason> {
        self.endings()
            .into_iter()
            .filter_map(|(_, ending)| match ending? {
                SendFailure::Withheld { reason } => Some(reason),
                _ => None,
            })
            .collect()
    }

    fn messages(&self, with: &str) -> Vec<&ChatMessage> {
        let folded = self.client.isupport().fold(with);
        self.client
            .model()
            .conversation(&folded)
            .map(|conversation| conversation.log.iter().collect())
            .unwrap_or_default()
    }

    /// Every page of history that came, in the order it did.
    fn pages(&self) -> Vec<&[ChatMessage]> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::HistoryPage { messages, .. } => Some(messages.as_slice()),
                _ => None,
            })
            .collect()
    }

    fn last(&self, with: &str) -> Option<&ChatMessage> {
        self.messages(with).pop()
    }

    fn last_text(&self, with: &str) -> Option<&str> {
        self.last(with).map(|message| message.text.as_str())
    }

    fn state(&self) -> &EncryptionState {
        self.events
            .iter()
            .rev()
            .find_map(|event| match event {
                Event::EncryptionChanged { state, .. } => Some(state),
                _ => None,
            })
            .unwrap_or(&EncryptionState::None)
    }

    fn is_live(&self) -> bool {
        matches!(self.state(), EncryptionState::Established { .. })
    }

    /// The raw lines we refused to send: who each was for, what it said, and why.
    fn handed_back(&self) -> Vec<(&str, &str, WithheldReason)> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::MessageWithheld { nick, text, reason } => {
                    Some((nick.as_str(), text.expose(), *reason))
                }
                _ => None,
            })
            .collect()
    }

    fn assert_never_sent(&self, text: &str) {
        let leaked: Vec<&String> = self
            .sent
            .iter()
            .filter(|line| line.contains(text))
            .collect();
        assert!(leaked.is_empty(), "plain text left: {leaked:?}");
    }
}

fn of_kind(kind: SendKind) -> SendOptions {
    SendOptions {
        kind,
        ..SendOptions::default()
    }
}

fn withheld(reason: WithheldReason) -> SendFailure {
    SendFailure::Withheld { reason }
}

/// Deliver what both sent until neither has more to say.
fn relay(alice: &mut Person, bob: &mut Person, caps: &str) {
    let mut msgid = alice.sent.len() + bob.sent.len();
    for _ in 0..200 {
        let is_pacing = alice.catch_up() | bob.catch_up();
        let from_alice = alice.take_lines();
        let from_bob = bob.take_lines();
        if !is_pacing && from_alice.is_empty() && from_bob.is_empty() {
            return;
        }
        for line in from_alice {
            msgid += 1;
            deliver(alice, bob, line, msgid, caps);
        }
        for line in from_bob {
            msgid += 1;
            deliver(bob, alice, line, msgid, caps);
        }
    }
    let unsettled = alice.take_lines().len() + bob.take_lines().len();
    assert_eq!(unsettled, 0, "the two clients never settle");
}

fn deliver(from: &mut Person, to: &mut Person, mut line: RawMessage, msgid: usize, caps: &str) {
    if line.is("PING") {
        from.feed(&format!(
            ":srv PONG srv {}",
            line.trailing().unwrap_or_default()
        ));
    }
    if !["PRIVMSG", "NOTICE", "TAGMSG"].contains(&line.command.as_str()) {
        return;
    }
    line.source = Some(MessageSource {
        name: from.nick.clone(),
        user: Some("u".to_owned()),
        host: Some("h".to_owned()),
    });
    line.tags.set(MessageTag::new("msgid", format!("m{msgid}")));
    let echo = line.to_string();
    let label = line.tag("label").map(str::to_owned);
    line.tags.remove("label");
    if line.param(0) == Some(to.nick.as_str()) {
        to.feed(&line.to_string());
    }
    if caps.contains("echo-message") {
        from.feed(&echo);
    } else if let Some(label) = label {
        from.feed(&format!("@label={label} :srv ACK"));
    }
}

fn pair(caps: &str) -> (Person, Person) {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    alice.connect(caps);
    bob.connect(caps);
    alice.act("bob", EncryptionAction::Start);
    relay(&mut alice, &mut bob, caps);
    bob.accept("alice");
    relay(&mut alice, &mut bob, caps);
    assert!(alice.is_live() && bob.is_live());
    // the server counts the handshake as well, and what follows it has to go out at once
    alice.wait(20_000);
    bob.wait(20_000);
    (alice, bob)
}

/// A file the host sealed and uploaded, and the bytes it uploaded.
fn sealed_file(person: &mut Person) -> Option<(EncryptedFile, Vec<u8>)> {
    let sealed = person.client.encrypt_file(b"a photo").ok()?;
    let file = EncryptedFile {
        url: "https://files.example/1".to_owned(),
        key: sealed.key,
        nonce: sealed.nonce,
        mime: "image/png".to_owned(),
        name: "photo.png".to_owned(),
        size: 7,
    };
    Some((file, sealed.upload))
}

/// Send the secret through every way there is to say something to a person.
fn say_it_every_way(person: &mut Person, to: &str) {
    for target in [
        to,
        &format!("{to}!u@h"),
        &to.to_uppercase(),
        &format!("#room,{to}"),
        &format!("{to} x"),
        &format!("@{to}"),
    ] {
        person.say(target, SECRET);
        person.say(target, &format!("{SECRET}\n{SECRET}"));
    }
    person.send(to, SECRET, of_kind(SendKind::Notice));
    person.act_out(to, SECRET);
    for line in [
        format!("PRIVMSG {to} :{SECRET}"),
        format!("privmsg #room,{to} :{SECRET}"),
        format!("notice {to} :{SECRET}"),
        format!("  PRIVMSG {to} :{SECRET}"),
        format!("CPRIVMSG {to} #room :{SECRET}"),
        format!("@+draft/reply=x PRIVMSG {to} :{SECRET}"),
        format!("@batch=1 PRIVMSG {to} :{SECRET}"),
        format!("CNOTICE {to} #room :{SECRET}"),
        format!("MEMO SEND {to} :{SECRET}"),
        format!(":alice PRIVMSG {to} :{SECRET}"),
    ] {
        person.write(line);
    }
    while person.catch_up() {}
    person.take_lines();
}

#[test]
fn an_encrypted_chat_reads_the_same_on_both_sides_and_not_on_the_wire() {
    for caps in [ECHO, NO_ECHO] {
        let (mut alice, mut bob) = pair(caps);
        alice.say("bob", SECRET);
        relay(&mut alice, &mut bob, caps);
        let received = bob.last("alice").expect("arrived");
        assert_eq!(received.text, SECRET);
        assert_eq!(received.encryption, Some(MessageEncryption::Encrypted));
        let own = alice.last("bob").expect("shown");
        assert_eq!((own.text.as_str(), own.own), (SECRET, true));
        assert_eq!(own.encryption, Some(MessageEncryption::Encrypted));
        assert_eq!(own.msgid.is_some(), caps == ECHO);
        assert_eq!(alice.messages("bob").len(), 1, "one row for one message");

        bob.say("alice", "and back");
        relay(&mut alice, &mut bob, caps);
        assert_eq!(alice.last_text("bob"), Some("and back"));
        alice.assert_never_sent(SECRET);
    }
}

#[test]
fn a_push_leaves_an_encrypted_message_for_the_copy_of_the_server_to_open() {
    let (mut alice, mut bob) = pair(NO_ECHO);
    alice.say("bob", SECRET);
    let mut lines = alice.take_lines().into_iter();
    let line = lines.find(|line| line.is("PRIVMSG")).expect("sent");
    bob.read_pushed("alice", &line, 900);
    let closed = bob.last("alice").expect("shown");
    assert_eq!(closed.encryption, Some(MessageEncryption::Unreadable));
    assert_eq!((closed.text.as_str(), closed.pushed), ("", true));

    deliver(&mut alice, &mut bob, line, 900, NO_ECHO);
    let opened = bob.last("alice").expect("still there");
    assert_eq!(opened.encryption, Some(MessageEncryption::Encrypted));
    assert_eq!((opened.text.as_str(), opened.pushed), (SECRET, false));
    assert_eq!(bob.messages("alice").len(), 1);
    assert!(bob.is_live());
}

#[test]
fn the_pushes_of_one_long_message_end_as_one_row() {
    for pushes in 1..=2 {
        let (mut alice, mut bob) = pair(NO_ECHO);
        let (mut file, _) = sealed_file(&mut alice).expect("seeded");
        file.url.push_str(&"x".repeat(500));
        alice.send_file("bob", file.clone(), "");
        let mut lines = alice.take_lines();
        lines.retain(|line| line.is("PRIVMSG"));
        assert_eq!(lines.len(), 2);
        bob.events.clear();
        for (number, line) in lines.iter().take(pushes).enumerate() {
            bob.read_pushed("alice", line, 900 + number);
        }
        for (number, line) in lines.into_iter().enumerate() {
            deliver(&mut alice, &mut bob, line, 900 + number, NO_ECHO);
        }
        let held = bob.messages("alice");
        assert_eq!(held.len(), 1, "{pushes}");
        let whole = Some(MessageEncryption::File { file });
        assert_eq!((&held[0].encryption, held[0].pushed), (&whole, false));

        let mut added = 0;
        let mut stored = std::collections::BTreeMap::new();
        for event in &bob.events {
            let Event::ModelChanged { change } = event else {
                continue;
            };
            match change {
                ModelChange::MessageAdded { message, .. } => {
                    added += 1;
                    stored.insert(message.key, message);
                }
                ModelChange::MessageReplaced { key, message, .. } => {
                    stored.remove(key);
                    stored.insert(message.key, message);
                }
                _ => {}
            }
        }
        assert_eq!(added, pushes, "the message is news once");
        assert_eq!(
            stored.into_values().map(|held| &**held).collect::<Vec<_>>(),
            held
        );
    }
}

#[test]
fn a_text_of_several_lines_and_an_action_stay_one_message() {
    let (mut alice, mut bob) = pair(ECHO);
    let text = format!("one\ntwo {}\nthree", "x".repeat(500));
    alice.say("bob", &text);
    alice.act_out("bob", "waves");
    relay(&mut alice, &mut bob, ECHO);
    let received = bob.messages("alice");
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].text, text);
    assert_eq!(received[1].text, "waves");
    assert_eq!(alice.messages("bob").len(), 2);
    assert_eq!(alice.messages("bob")[0].text, text);
}

#[test]
fn every_message_of_a_long_text_is_one_line_on_the_wire() {
    let (mut alice, mut bob) = pair(ECHO);
    let lines: Vec<String> = (0..40).map(|n| format!("line {n} {SECRET}")).collect();
    let words: Vec<String> = (0..400).map(|n| format!("wörd{n}")).collect();
    for (text, separator) in [
        (lines.join("\n"), "\n"),
        (words.join(" "), ""),
        ("é".repeat(2_000), ""),
    ] {
        let (sent, before) = (alice.sent.len(), bob.messages("alice").len());
        alice.say("bob", &text);
        alice.act_out("bob", &text);
        relay(&mut alice, &mut bob, ECHO);
        let received: Vec<&str> = bob.messages("alice")[before..]
            .iter()
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(received.len(), alice.sent.len() - sent, "one line each");
        assert_eq!(
            received.join(separator),
            [text.clone(), text].join(separator)
        );
        assert_eq!(alice.messages("bob").len(), bob.messages("alice").len());
    }
    alice.assert_all_arrived();
}

#[test]
fn a_message_is_confirmed_once_and_shown_once() {
    let labels_only = "message-tags labeled-response batch";
    for caps in [ECHO, "message-tags echo-message", labels_only, NO_ECHO] {
        let (mut alice, mut bob) = pair(caps);
        let text = format!("{SECRET}\n").repeat(60).trim_end().to_owned();
        alice.say("bob", &text);
        relay(&mut alice, &mut bob, caps);
        alice.assert_all_arrived();
        for messages in [alice.messages("bob"), bob.messages("alice")] {
            assert!(messages.len() > 1);
            let texts: Vec<&str> = messages.iter().map(|shown| shown.text.as_str()).collect();
            assert_eq!(texts.join("\n"), text, "{caps}");
            let is_encrypted =
                |shown: &&ChatMessage| shown.encryption == Some(MessageEncryption::Encrypted);
            assert!(messages.iter().all(is_encrypted), "{caps}");
        }
        alice.assert_never_sent(SECRET);
    }
}

#[test]
fn a_message_that_stays_here_ends_once_and_says_why() {
    let mut offered = Person::new("alice", 1, SavedKeys::default());
    offered.connect(ECHO);
    offered.act("bob", EncryptionAction::Start);
    offered.say("bob", SECRET);
    let not_ready = withheld(WithheldReason::NotReady);
    assert_eq!(offered.endings(), [(1, Some(not_ready))]);

    let (mut live, _) = pair(ECHO);
    live.send("bob", SECRET, of_kind(SendKind::Notice));
    let not_encryptable = withheld(WithheldReason::NotEncryptable);
    assert_eq!(live.endings(), [(1, Some(not_encryptable))]);

    let (mut dropped, _) = pair(ECHO);
    for _ in 0..30 {
        dropped.say("bob", SECRET);
    }
    dropped.client.handle_disconnected();
    dropped.collect();
    let endings = dropped.endings();
    assert_eq!(endings.len(), 30);
    assert_eq!(endings[0].1, Some(SendFailure::Unanswered));
    assert_eq!(endings[29].1, Some(SendFailure::Disconnected));

    for person in [offered, live, dropped] {
        assert_eq!(person.handed_back(), []);
        person.assert_never_sent(SECRET);
    }
}

#[test]
fn what_was_said_in_private_stays_private_when_encryption_ends_before_its_turn() {
    let (mut alice, mut bob) = pair(ECHO);
    for _ in 0..20 {
        alice.say("bob", SECRET);
    }
    alice.act("bob", EncryptionAction::End);
    relay(&mut alice, &mut bob, ECHO);
    alice.assert_never_sent(SECRET);
    let endings = alice.endings();
    assert_eq!(endings.len(), 20);
    let not_encrypted = withheld(WithheldReason::NotEncrypted);
    assert!(endings.contains(&(20, Some(not_encrypted))));
}

/// What happens to a message that has to be encrypted, or nothing when it goes out.
fn verdict(state: &EncryptionState) -> Option<WithheldReason> {
    match state {
        EncryptionState::None | EncryptionState::OfferReceived => {
            Some(WithheldReason::NotEncrypted)
        }
        EncryptionState::Established {
            peer_closed: false, ..
        } => None,
        EncryptionState::Established {
            peer_closed: true, ..
        }
        | EncryptionState::Negotiating
        | EncryptionState::Stopped { .. } => Some(WithheldReason::NotReady),
        EncryptionState::KeyChanged { .. } => Some(WithheldReason::KeyChanged),
    }
}

/// Somebody who has a chat with bob, in every state that chat can be in.
fn in_every_state() -> Vec<Person> {
    let new = |caps: &str| {
        let mut alice = Person::new("alice", 1, SavedKeys::default());
        alice.connect(caps);
        alice.feed(":bob!u@h PRIVMSG alice :hello");
        alice
    };
    let started = |caps: &str| {
        let mut alice = new(caps);
        alice.act("bob", EncryptionAction::Start);
        alice
    };
    let offered = || {
        let mut alice = new(ECHO);
        let mut bob = Person::new("bob", 2, SavedKeys::default());
        bob.connect(ECHO);
        bob.act("alice", EncryptionAction::Start);
        relay(&mut alice, &mut bob, ECHO);
        alice
    };
    let live = || pair(ECHO).0;

    let mut renamed = started(ECHO);
    renamed.wait(20_000);
    let mut rob = Person::new("rob", 2, SavedKeys::default());
    rob.connect(ECHO);
    rob.act("alice", EncryptionAction::Start);
    relay(&mut renamed, &mut rob, ECHO);
    renamed.feed(":rob!u@h NICK bob");

    let mut without_keys = Person::unloaded("alice", 1);
    without_keys.connect(ECHO);
    let mut rejecting = offered();
    rejecting.act("bob", EncryptionAction::Reject);
    let mut ended = live();
    ended.act("bob", EncryptionAction::End);

    let mut unanswered = started(ECHO);
    unanswered.wait(20_000);
    let mut rejected = started(ECHO);
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    bob.connect(ECHO);
    relay(&mut rejected, &mut bob, ECHO);
    bob.act("alice", EncryptionAction::Reject);
    relay(&mut rejected, &mut bob, ECHO);
    let mut reconnected = live();
    reconnected.client.handle_disconnected();
    reconnected.connect(ECHO);
    let keys = live().saved.unwrap_or_default();
    let mut restarted = Person::new("alice", 9, keys);
    restarted.connect(ECHO);
    let mut outdated = started(ECHO);
    // an offer of a version we do not know
    outdated.feed("@+obby.world/e2ee=eyJ0IjoiaW5pdCIsInYiOjJ9 :bob!u@h PRIVMSG alice :?obe2ee:");
    let mut unseeded = Person::new("alice", 1, SavedKeys::default());
    unseeded.client = Client::new(Config::new("alice"));
    unseeded.client.load_keys(SavedKeys::default());
    unseeded.connect(ECHO);
    unseeded.act("bob", EncryptionAction::Start);

    let mut verified = live();
    let safety_number = verified.shown();
    verified.act("bob", EncryptionAction::MarkVerified { safety_number });
    let (mut closed, mut bob) = pair(ECHO);
    bob.act("alice", EncryptionAction::End);
    relay(&mut closed, &mut bob, ECHO);
    let mut changed = live();
    let mut other = Person::new("bob", 9, SavedKeys::default());
    other.connect(ECHO);
    other.act("alice", EncryptionAction::Start);
    relay(&mut changed, &mut other, ECHO);

    vec![
        new(ECHO),
        renamed,
        without_keys,
        offered(),
        rejecting,
        ended,
        started(ECHO),
        started("batch"),
        unanswered,
        rejected,
        reconnected,
        restarted,
        outdated,
        unseeded,
        live(),
        verified,
        closed,
        changed,
    ]
}

#[test]
fn the_chat_list_says_in_every_state_whether_a_text_leaves_as_it_is() {
    for mut alice in in_every_state() {
        let state = chat(&alice).unwrap_or_default();
        alice.take_lines();
        alice.sent.clear();
        alice.say("bob", SECRET);
        alice.take_lines();
        let is_in_the_open = alice.sent.iter().any(|line| line.contains(SECRET));
        let is_said_to_be = matches!(
            state,
            EncryptionState::None | EncryptionState::OfferReceived
        );
        assert_eq!(is_in_the_open, is_said_to_be, "{state:?}");
    }
}

fn encrypted_only() -> SendOptions {
    SendOptions {
        encrypted_only: true,
        ..SendOptions::default()
    }
}

#[test]
fn a_message_that_has_to_be_encrypted_is_or_never_leaves_in_any_state() {
    let mut seen = Vec::new();
    for mut alice in in_every_state() {
        let state = chat(&alice).unwrap_or_default();
        alice.take_lines();
        let said = alice.said;
        alice.send("bob", SECRET, encrypted_only());
        while alice.catch_up() {}
        alice.take_lines();
        alice.assert_never_sent(SECRET);
        let reason = verdict(&state);
        let ended: Vec<_> = reason
            .map(|reason| (said + 1, Some(withheld(reason))))
            .into_iter()
            .collect();
        assert_eq!(alice.endings(), ended, "{state:?}");
        seen.push(state);
    }
    let kinds = |state: &EncryptionState| core::mem::discriminant(state);
    let distinct: std::collections::HashSet<_> = seen.iter().map(kinds).collect();
    assert_eq!(distinct.len(), 6, "{seen:?}");
    let has = |wanted: EncryptionProblem| {
        let is_it = |state: &EncryptionState| *state == EncryptionState::Stopped { reason: wanted };
        seen.iter().any(is_it)
    };
    for reason in [
        EncryptionProblem::SessionLost,
        EncryptionProblem::NoResponse,
        EncryptionProblem::Rejected,
        EncryptionProblem::UnsupportedVersion,
        EncryptionProblem::UnsupportedServer,
        EncryptionProblem::NotSeeded,
    ] {
        assert!(has(reason), "{reason:?} in {seen:?}");
    }
}

#[test]
fn a_message_that_has_to_be_encrypted_reaches_only_its_reader() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.send("bob", SECRET, encrypted_only());
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(bob.last_text("alice"), Some(SECRET));
    alice.assert_all_arrived();

    for target in ["#room", "eve", "@#room"] {
        let said = alice.said;
        alice.send(target, SECRET, encrypted_only());
        let failed = (said + 1, Some(withheld(WithheldReason::NotEncrypted)));
        assert_eq!(alice.endings().pop(), Some(failed), "{target}");
    }
    let mut unreadable = Person::new("alice", 9, SavedKeys::malformed());
    unreadable.connect(ECHO);
    unreadable.send("bob", SECRET, encrypted_only());
    assert_eq!(unreadable.refusals(), [WithheldReason::KeysUnavailable]);
    for person in [&mut alice, &mut unreadable] {
        person.take_lines();
        person.assert_never_sent(SECRET);
    }
}

#[test]
fn a_message_cut_for_a_batch_opens_none_once_the_chat_is_encrypted() {
    let caps = format!("{ECHO} draft/multiline=max-bytes=4096,max-lines=15");
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(&caps);
    for _ in 0..20 {
        alice.say("bob", "said\nin the open");
    }
    alice.act("bob", EncryptionAction::Start);
    let before = alice.take_lines().len();
    assert!(before > 0);
    while alice.catch_up() {}
    let later = alice.take_lines();
    assert!(
        later
            .iter()
            .all(|line| !line.is("BATCH") && !line.is("PRIVMSG"))
    );
}

#[test]
fn a_message_that_never_ends_shows_as_unreadable() {
    let (mut alice, mut bob) = pair(ECHO);
    let (mut file, _) = sealed_file(&mut alice).expect("seeded");
    file.url.push_str(&"x".repeat(500));
    alice.send_file("bob", file, "");
    let mut lines = alice.take_lines();
    assert_eq!(lines.len(), 2);
    let mut first = lines.swap_remove(0);
    first.source = Some(MessageSource::parse("alice!u@h"));
    bob.feed(&first.to_string());
    for ms in [1_000, 30_000] {
        assert_eq!(bob.last("alice"), None);
        bob.wait(ms);
    }
    let lost = bob.last("alice").expect("shown");
    assert_eq!(lost.encryption, Some(MessageEncryption::Unreadable));
    assert_eq!((lost.text.as_str(), lost.own), ("", false));
}

#[test]
fn a_caption_with_no_room_beside_its_file_follows_as_a_text() {
    let (mut alice, mut bob) = pair(ECHO);
    let (file, _) = sealed_file(&mut alice).expect("seeded");
    let caption = "look ".repeat(300).trim_end().to_owned();
    alice.send_file("bob", file.clone(), &caption);
    relay(&mut alice, &mut bob, ECHO);
    let received = bob.messages("alice");
    let (shown, rest) = received.split_first().expect("arrives");
    assert_eq!(
        shown.encryption,
        Some(MessageEncryption::File { file: file.clone() })
    );
    assert_eq!(shown.text, "");
    let texts: Vec<&str> = rest.iter().map(|message| message.text.as_str()).collect();
    assert_eq!(texts.concat(), caption);

    let mut endless = file;
    endless.url.push_str(&"x".repeat(1_000));
    alice.wait(20_000);
    let before = alice.sent.len();
    alice.send_file("bob", endless, &caption);
    alice.take_lines();
    assert_eq!(
        alice.sent.len(),
        before,
        "a caption never goes without its file"
    );
    assert_eq!(alice.refusals(), [WithheldReason::TooLong]);
}

#[test]
fn a_reply_stays_a_reply() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.write(format!(
        "@+draft/reply=earlier;+secret/tag=do\\snot\\ssend PRIVMSG bob :{SECRET}"
    ));
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(
        bob.last("alice")
            .and_then(|message| message.reply_to.as_deref()),
        Some("earlier")
    );
    alice.assert_never_sent("+secret/tag");
}

#[test]
fn no_way_of_saying_something_sends_plain_text_in_any_stopped_state() {
    let mut started = Person::new("alice", 1, SavedKeys::default());
    started.connect(ECHO);
    started.act("bob", EncryptionAction::Start);

    let (mut disconnected, _) = pair(ECHO);
    disconnected.client.handle_disconnected();

    let (mut reconnected, _) = pair(ECHO);
    reconnected.client.handle_disconnected();
    reconnected.connect(ECHO);

    let (mut live, _) = pair(ECHO);
    let keys = live.saved.clone().expect("saved");
    let mut restarted = Person::new("alice", 9, keys.clone());
    restarted.connect(ECHO);

    let mut damaged = keys;
    damaged.version = 99;
    let mut unreadable = Person::new("alice", 9, damaged);
    unreadable.connect(ECHO);
    assert!(unreadable.events.contains(&Event::KeysRejected {
        reason: KeysProblem::UnsupportedVersion
    }));

    let mut no_tags = Person::new("alice", 9, SavedKeys::default());
    no_tags.connect("batch");
    no_tags.act("bob", EncryptionAction::Start);
    assert_eq!(
        no_tags.state(),
        &EncryptionState::Stopped {
            reason: EncryptionProblem::UnsupportedServer
        }
    );

    for person in [
        &mut live,
        &mut started,
        &mut disconnected,
        &mut reconnected,
        &mut restarted,
        &mut unreadable,
        &mut no_tags,
    ] {
        say_it_every_way(person, "bob");
        person.assert_never_sent(SECRET);
        let is_down = person.client.phase() == ConnectionPhase::Disconnected;
        person.client.handle_disconnected();
        person.collect();
        assert_eq!(person.endings().len() as u64, person.said, "each ends once");
        assert_eq!(person.handed_back().is_empty(), is_down);
    }
}

#[test]
fn a_server_cannot_turn_a_person_into_a_channel() {
    for tokens in [
        "CHANTYPES=#b",
        "STATUSMSG=bo",
        "CHANTYPES=#br STATUSMSG=bo@",
        "CHANTYPES=abBR@",
    ] {
        let (mut live, _) = pair(ECHO);
        let mut unreadable = Person::new("alice", 9, SavedKeys::malformed());
        unreadable.connect(ECHO);
        for person in [&mut live, &mut unreadable] {
            person.feed(&format!(":srv 005 alice {tokens} :are supported"));
            say_it_every_way(person, "bob");
            person.assert_never_sent(SECRET);
        }
    }
}

#[test]
fn a_channel_is_nobody_to_encrypt_with() {
    let (mut alice, _) = pair(ECHO);
    let (file, _) = sealed_file(&mut alice).expect("seeded");
    alice.act("#room", EncryptionAction::Start);
    alice.act("@#room", EncryptionAction::Start);
    alice.send_file("#room", file, "");
    assert_eq!(alice.refusals(), [WithheldReason::NotEncryptable]);
    alice.say("#room", "hello room");
    let sent = alice.take_lines();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].trailing(), Some("hello room"));
}

#[test]
fn a_nick_with_a_hostmask_is_the_same_person() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(ECHO);
    alice.act("bob!u@h", EncryptionAction::Start);
    say_it_every_way(&mut alice, "bob");
    alice.assert_never_sent(SECRET);
}

#[test]
fn a_refused_line_hands_back_its_text() {
    let (mut alice, _) = pair(ECHO);
    alice.write(format!("CPRIVMSG bob #room :{SECRET}"));
    alice.write(format!("NOTICE bob :{SECRET}"));
    let refused = ("bob", SECRET, WithheldReason::NotEncryptable);
    assert_eq!(alice.handed_back(), [refused, refused]);
}

#[test]
fn loading_keys_late_or_twice_forgets_no_encrypted_chat() {
    let mut late = Person::unloaded("alice", 1);
    late.act("Bob[1]", EncryptionAction::Start);
    late.client.load_keys(SavedKeys::default());

    let (mut twice, _) = pair(ECHO);
    twice.client.load_keys(SavedKeys::default());
    let (mut unreadable, _) = pair(ECHO);
    unreadable.client.load_keys(SavedKeys::malformed());

    for (person, nick) in [
        (&mut late, "Bob[1]"),
        (&mut twice, "bob"),
        (&mut unreadable, "bob"),
    ] {
        person.connect(ECHO);
        say_it_every_way(person, nick);
        person.assert_never_sent(SECRET);
    }
    let saved = late
        .saved
        .expect("the choice is stored once the keys are known");
    assert!(saved.peers[0].encrypted);
}

#[test]
fn a_chat_that_shows_as_encrypted_is_so_whatever_its_name_starts_with() {
    for nick in [
        "@carol",
        "%carol",
        "+carol",
        "^carol",
        "carol@",
        "carol!",
        "@",
        "carol,dan",
    ] {
        let (mut alice, _) = pair(ECHO);
        alice.feed(&format!(":bob!u@h NICK {nick}"));
        let chats = alice.client.targets();
        let chat = chats.iter().find(|chat| chat.name == nick);
        assert_ne!(chat.expect(nick).encryption, EncryptionState::None);
        alice.say(nick, SECRET);
        alice.write(format!("NOTICE {nick} :{SECRET}"));
        alice.assert_never_sent(SECRET);
        assert!(!alice.client.may_keep(nick), "{nick}");
    }
}

#[test]
fn only_a_text_that_leaves_as_plain_text_for_a_person_or_a_channel_may_be_kept() {
    let (mut alice, _) = pair(ECHO);
    alice.feed(":srv 005 alice CHANTYPES=#^ :are supported");
    for kept in [
        "#obby",
        "@#obby",
        "#nickserv",
        "^voice",
        "carol",
        "@carol",
        "carol!u@h",
        "carol%irc.test",
        "carol,#obby",
        "qx",
    ] {
        assert!(alice.client.may_keep(kept), "{kept}");
    }
    let encrypted = [
        "bob",
        "BOB",
        "@bob",
        "%bob",
        "bob@irc.test",
        "bob!u@h",
        "bob%host",
        "carol,bob",
        "bob,#obby",
    ];
    let services = [
        "NickServ",
        "nickserv@services.dal.net",
        "@NickServ",
        "NICKSERV!s@h",
        "Q",
        "Q@CServe.quakenet.org",
        "x@channels.undernet.org",
        "AuthServ",
        "Global",
        "*status",
        "#obby,NickServ",
    ];
    let nobody = [
        "",
        ",",
        "carol,",
        "carol bob",
        "#obby bob",
        "carol\r\nx",
        ":carol",
        "irc.example.org",
        "$*.org",
        "$$*",
        "@",
        "!u@h",
    ];
    for unkept in encrypted.into_iter().chain(services).chain(nobody) {
        assert!(!alice.client.may_keep(unkept), "{unkept:?}");
    }

    alice.act("bob", EncryptionAction::End);
    assert!(alice.client.may_keep("bob"));
}

#[test]
fn without_the_stored_keys_only_what_goes_to_a_channel_may_be_kept() {
    let mut unread = Person::unloaded("alice", 1);
    let mut broken = Person::new("alice", 1, SavedKeys::malformed());
    for person in [&mut unread, &mut broken] {
        person.connect(ECHO);
        assert!(!person.client.may_keep("carol"));
        assert!(!person.client.may_keep("#obby,carol"));
        assert!(person.client.may_keep("#obby"));
        person.client.load_keys(SavedKeys::default());
        assert!(person.client.may_keep("carol"));
    }
}

/// Every private chat in the list, and how encrypted it is.
fn listed(person: &Person) -> Vec<(String, EncryptionState)> {
    let targets = person.client.targets().into_iter();
    targets
        .map(|target| (target.name, target.encryption))
        .collect()
}

fn established(name: &str) -> (String, EncryptionState) {
    let state = EncryptionState::Established {
        verified: false,
        peer_closed: false,
    };
    (name.to_owned(), state)
}

fn stopped(name: &str) -> (String, EncryptionState) {
    let reason = EncryptionProblem::SessionLost;
    (name.to_owned(), EncryptionState::Stopped { reason })
}

#[test]
fn the_chat_list_has_everybody_encryption_is_about_before_a_message() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    alice.connect(ECHO);
    bob.connect(ECHO);
    alice.act("bob", EncryptionAction::Start);
    let negotiating = ("bob".to_owned(), EncryptionState::Negotiating);
    assert_eq!(listed(&alice), [negotiating]);
    relay(&mut alice, &mut bob, ECHO);
    let offered = ("alice".to_owned(), EncryptionState::OfferReceived);
    assert_eq!(listed(&bob), [offered]);
    let safety_number = bob.client.targets().remove(0).safety_number;
    assert!(safety_number.is_some() && safety_number == alice.client.safety_number());

    bob.accept("alice");
    relay(&mut alice, &mut bob, ECHO);
    alice.say("bob", "hi");
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(listed(&alice), [established("bob")]);
    assert_eq!(listed(&bob), [established("alice")]);

    bob.act("alice", EncryptionAction::End);
    bob.client.handle_disconnected();
    assert_eq!(listed(&bob), [("alice".to_owned(), EncryptionState::None)]);
    let saved = alice.saved.clone().expect("the choice was stored");
    let restarted = Person::new("alice", 3, saved);
    assert_eq!(listed(&restarted), [stopped("bob")]);
}

#[test]
fn after_a_nick_change_the_chat_list_has_both_names_until_the_user_lets_go_of_the_old_one() {
    for has_talked in [true, false] {
        let (mut alice, mut bob) = pair(ECHO);
        if has_talked {
            alice.say("bob", "hi");
            relay(&mut alice, &mut bob, ECHO);
        }
        alice.feed(":bob!u@h NICK robert");
        assert_eq!(listed(&alice), [stopped("bob"), established("robert")]);
        alice.feed(":robert!u@h NICK Robert");
        assert_eq!(listed(&alice).len(), 2, "Robert is robert");
        let saved = alice.saved.clone().expect("the choice was stored");
        let restarted = Person::new("alice", 3, saved);
        assert_eq!(listed(&restarted), [stopped("bob"), stopped("robert")]);

        alice.say("bob", SECRET);
        alice.assert_never_sent(SECRET);
        alice.act("bob", EncryptionAction::End);
        let left = listed(&alice);
        assert!(left.iter().all(|(name, _)| name != "bob"), "{left:?}");
        alice.say("bob", "hello");
        alice.take_lines();
        let is_text = |line: &String| line.ends_with("PRIVMSG bob hello");
        assert!(alice.sent.iter().any(is_text), "the user let go of it");
    }
}

/// The nick the chat list says somebody has now.
fn renamed_to(person: &Person, name: &str) -> Option<String> {
    let mut targets = person.client.targets().into_iter();
    targets.find(|target| target.name == name)?.renamed_to
}

#[test]
fn an_old_name_says_who_has_it_no_more_until_somebody_uses_it() {
    let (mut alice, _) = pair(ECHO);
    alice.feed(":bob!u@h NICK robert");
    assert_eq!(renamed_to(&alice, "bob").as_deref(), Some("robert"));
    assert_eq!(renamed_to(&alice, "robert"), None);

    let restart = |person: &Person| {
        let saved = person.saved.clone().expect("the choice was stored");
        Person::new("alice", 3, saved)
    };
    let mut restarted = restart(&alice);
    assert_eq!(renamed_to(&restarted, "bob").as_deref(), Some("robert"));
    assert_eq!(renamed_to(&restarted, "robert"), None, "a contact");
    restarted.connect(ECHO);
    restarted.feed(":robert!u@h NICK bobby");
    assert_eq!(
        renamed_to(&restarted, "robert"),
        None,
        "anybody can be robert"
    );

    alice.feed(":robert!u@h NICK bob");
    assert_eq!(renamed_to(&alice, "bob"), None);
    assert_eq!(renamed_to(&alice, "robert").as_deref(), Some("bob"));
    assert_eq!(renamed_to(&restart(&alice), "bob"), None);

    alice.say("robert", "hi");
    assert_eq!(renamed_to(&alice, "robert"), None, "we write to them");
    assert_eq!(renamed_to(&restart(&alice), "robert"), None);
}

#[test]
fn a_name_that_was_somebody_elses_before_stays_a_contact() {
    let (mut alice, _) = pair(ECHO);
    alice.feed(":carol!u@h PRIVMSG alice :hi");
    alice.feed(":bob!u@h NICK carol");
    assert_eq!(renamed_to(&alice, "bob").as_deref(), Some("carol"));
    alice.feed(":carol!u@h NICK mallory");
    assert_eq!(renamed_to(&alice, "carol"), None);
    assert_eq!(renamed_to(&alice, "bob").as_deref(), Some("carol"));
}

#[test]
fn an_encrypted_row_of_a_push_gives_way_only_to_an_encrypted_message() {
    let (mut alice, mut bob) = pair(NO_ECHO);
    alice.say("bob", SECRET);
    let lines = alice.take_lines();
    let line = lines.iter().find(|line| line.is("PRIVMSG")).expect("sent");
    bob.read_pushed("alice", line, 900);
    bob.feed("@msgid=m900 :alice!u@h PRIVMSG bob :in the open");
    let held = bob.messages("alice");
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].encryption, Some(MessageEncryption::Unreadable));
}

#[test]
fn an_encrypted_push_without_an_id_is_the_message_that_opens() {
    let (mut alice, mut bob) = pair(NO_ECHO);
    alice.say("bob", SECRET);
    let mut lines = alice.take_lines().into_iter();
    let line = lines.find(|line| line.is("PRIVMSG")).expect("sent");
    bob.push(&line, "alice", None);
    deliver(&mut alice, &mut bob, line, 900, NO_ECHO);
    let held = bob.messages("alice");
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].text.as_str(), held[0].pushed), (SECRET, false));
}

#[cfg(feature = "serde")]
#[test]
fn keys_stored_without_the_new_name_of_somebody_still_load() {
    let (alice, _) = pair(ECHO);
    let saved = alice.saved.expect("the choice was stored");
    let mut json = serde_json::to_value(&saved).expect("json");
    let peer = json["peers"][0].as_object_mut().expect("a peer");
    assert!(peer.remove("renamed_to").is_some());
    let loaded: SavedKeys = serde_json::from_value(json).expect("keys");
    assert_eq!(loaded, saved);
}

#[test]
fn the_chat_list_says_what_happens_to_the_next_message_when_a_server_folds_names_another_way() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(ECHO);
    alice.act("{bob}", EncryptionAction::Start);
    alice.client.handle_disconnected();
    alice.connect(ECHO);
    alice.feed(":[bob]!u@h PRIVMSG alice :hi");
    let offered = |name: &str| (name.to_owned(), EncryptionState::Negotiating);
    let plain = ("[bob]".to_owned(), EncryptionState::None);
    assert_eq!(listed(&alice), [plain, offered("{bob}")]);

    alice.client.handle_disconnected();
    alice.connect_with(ECHO, "rfc1459");
    assert!(!alice.client.may_keep("[bob]"));
    assert_eq!(listed(&alice), [offered("[bob]")]);
}

#[test]
fn a_person_leaves_few_old_names_behind_and_none_that_we_used() {
    let (mut alice, _) = pair(ECHO);
    let used = ["bob", "bob7"];
    let mut last = "bob".to_owned();
    for number in 0..500 {
        let next = format!("bob{number}");
        alice.feed(&format!(":{last}!u@h NICK {next}"));
        if used.contains(&next.as_str()) {
            alice.say(&next, "hi");
        }
        last = next;
    }
    let names: Vec<String> = listed(&alice).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names.len(), used.len() + 10 + 1, "{names:?}");
    for name in used.iter().copied().chain(["bob498", "bob489"]) {
        assert!(names.iter().any(|held| held == name), "{name}: {names:?}");
        say_it_every_way(&mut alice, name);
    }
    alice.assert_never_sent(SECRET);

    let mut told = std::collections::BTreeMap::new();
    for event in &alice.events {
        if let Event::EncryptionChanged { nick, state, .. } = event {
            told.insert(nick.clone(), state.clone());
        }
    }
    told.retain(|_, state| *state != EncryptionState::None);
    assert!(told.into_keys().eq(names), "the host knows which are left");
}

#[test]
fn a_session_follows_a_nick_change_only_of_somebody_who_is_still_the_same() {
    let back = ":bob!u@h JOIN #obby";
    let taken = [":dan!u@h JOIN #obby", ":dan!u@h NICK bob"];
    for (lines, has_written, is_same) in [
        (&[][..], true, true),
        (&[":bob!u@h QUIT :bye"], false, false),
        (&[":bob!u@h PART #obby"], false, false),
        (&[":op!u@h KICK #obby bob :out"], false, false),
        (&[":op!u@h KICK #obby alice :out"], false, false),
        (&[":bob!u@h QUIT :bye", back], false, false),
        (&[":bob!u@h QUIT :bye", back], true, true),
        (&[":bob!u@h PART #obby", back], false, false),
        (&[":bob!u@h QUIT :bye", taken[0], taken[1]], false, false),
        (
            &[":alice!u@h PART #obby", ":alice!u@h JOIN #obby", back],
            false,
            false,
        ),
    ] {
        let (mut alice, mut bob) = pair(ECHO);
        alice.feed(":alice!u@h JOIN #obby");
        alice.feed(back);
        bob.say("alice", "still me");
        relay(&mut alice, &mut bob, ECHO);
        for line in lines {
            alice.feed(line);
        }
        if has_written {
            bob.say("alice", "me again");
            relay(&mut alice, &mut bob, ECHO);
        }
        alice.feed(":bob!u@h NICK carol");
        let both = if is_same {
            [stopped("bob"), established("carol")]
        } else {
            [established("bob"), stopped("carol")]
        };
        let people = listed(&alice).into_iter();
        let people: Vec<_> = people.filter(|(name, _)| name != "#obby").collect();
        assert_eq!(people, both, "{lines:?}");
        say_it_every_way(&mut alice, "carol");
        say_it_every_way(&mut alice, "bob");
        alice.assert_never_sent(SECRET);
    }
}

#[test]
fn a_nick_change_leaks_nothing_to_either_name() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.feed(":bob!u@h NICK robert");
    bob.feed(":bob!u@h NICK robert");
    bob.nick = "robert".to_owned();
    say_it_every_way(&mut alice, "bob");
    alice.assert_never_sent(SECRET);
    alice.say("robert", "same person");
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(bob.last_text("alice"), Some("same person"));
}

#[test]
fn a_raw_line_the_server_never_returned_comes_back_to_the_host() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.write("PRIVMSG bob arrived");
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(bob.last_text("alice"), Some("arrived"));
    alice.write(format!("PRIVMSG bob :{SECRET}"));
    alice.client.handle_disconnected();
    alice.collect();
    let lost = ("bob", SECRET, WithheldReason::Unconfirmed);
    assert_eq!(alice.handed_back(), [lost]);

    let (mut alice, _) = pair(ECHO);
    for index in 0..70 {
        alice.write(format!("PRIVMSG bob :message {index}"));
    }
    let texts: Vec<&str> = alice.handed_back().iter().map(|lost| lost.1).collect();
    assert_eq!(texts.len(), 6);
    assert_eq!(texts[0], "message 0");
}

#[test]
fn our_own_nick_change_offers_again_under_the_new_name() {
    for bob_sees_it in [true, false] {
        let (mut alice, mut bob) = pair(ECHO);
        alice.feed(":alice!u@h NICK alicia");
        alice.nick = "alicia".to_owned();
        if bob_sees_it {
            bob.feed(":alice!u@h NICK alicia");
        }
        relay(&mut alice, &mut bob, ECHO);
        if !bob_sees_it {
            assert_eq!(bob.state(), &EncryptionState::OfferReceived);
            bob.accept("alicia");
            relay(&mut alice, &mut bob, ECHO);
        }
        alice.say("bob", "it is still me");
        relay(&mut alice, &mut bob, ECHO);
        assert_eq!(bob.last_text("alicia"), Some("it is still me"));
        alice.assert_all_arrived();
    }
}

#[test]
fn an_encrypted_chat_tells_the_server_neither_typing_nor_reasons() {
    let (mut alice, _) = pair(&format!("{ECHO} draft/message-redaction"));
    let earlier = alice.sent.len();
    for state in [TypingState::Active, TypingState::Done] {
        alice.client.send(
            Command::SetTyping {
                target: "bob".into(),
                state,
            },
            alice.now(),
        );
        alice.client.send(
            Command::SetTyping {
                target: "#room".into(),
                state,
            },
            alice.now(),
        );
    }
    alice.client.send(
        Command::AddReaction {
            target: "bob".into(),
            msgid: "m1".into(),
            emoji: "+1".into(),
        },
        alice.now(),
    );
    alice.client.send(
        Command::RedactMessage {
            target: "bob".into(),
            msgid: "m1".into(),
            reason: Some(SECRET.to_owned()),
        },
        alice.now(),
    );
    alice.client.send(
        Command::RedactMessage {
            target: "#room".into(),
            msgid: "m1".into(),
            reason: Some("spam".to_owned()),
        },
        alice.now(),
    );
    alice.take_lines();
    let sent: Vec<&str> = alice.sent[earlier..]
        .iter()
        .map(|line| match line.split_once(' ') {
            Some((tags, rest)) if tags.starts_with('@') => rest,
            _ => line,
        })
        .collect();
    assert_eq!(
        sent,
        [
            "TAGMSG #room",
            "TAGMSG #room",
            "TAGMSG bob",
            "REDACT bob m1",
            "REDACT #room m1 spam",
        ]
    );
}

#[test]
fn a_raw_line_event_never_holds_what_was_encrypted() {
    let (mut alice, mut bob) = pair(ECHO);
    bob.say("alice", SECRET);
    let mut line = bob.take_lines().pop().expect("one frame");
    line.source = Some(MessageSource::parse("bob!u@h"));
    line.tags.set(MessageTag::new("msgid", "m900"));
    let first = RawMessage::parse("@msgid=m900 :bob!u@h PRIVMSG alice :taken").expect("parses");
    alice.feed(&first.to_string());
    alice.feed(&line.to_string());
    assert!(alice.events.iter().all(|event| match event {
        Event::RawLine { message } => !message.to_string().contains(SECRET),
        _ => true,
    }));
}

#[test]
fn printing_a_client_shows_no_private_text() {
    let (mut alice, mut bob) = pair(ECHO);
    let (file, _) = sealed_file(&mut alice).expect("seeded");
    alice.say("bob", SECRET);
    alice.send_file("bob", file, SECRET);
    let waiting = format!("{:?}", alice.client);
    relay(&mut alice, &mut bob, ECHO);
    alice.client.handle_disconnected();
    alice.say("bob", SECRET);
    alice.client.send(
        Command::SendRawLine {
            line: format!("PRIVMSG bob :{SECRET}").into(),
        },
        alice.now(),
    );
    let refused = format!("{:?}", alice.client);
    alice.collect();
    let printed = format!("{:?} {:?} {:?}", alice.client, bob.client, alice.events);
    for printed in [waiting, refused, printed] {
        assert!(!printed.contains(SECRET), "{printed}");
    }
    bob.feed(":alice!u@h PRIVMSG bob :in the clear");
    assert!(format!("{:?}", bob.last("alice")).contains("in the clear"));
}

#[test]
fn ending_encryption_is_what_brings_plain_text_back() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.act("bob", EncryptionAction::End);
    alice.say("bob", "in the clear");
    relay(&mut alice, &mut bob, ECHO);
    let received = bob.last("alice").expect("arrived");
    assert_eq!(received.text, "in the clear");
    assert_eq!(
        received.encryption,
        Some(MessageEncryption::Unprotected),
        "bob did not end it, so bob is told"
    );
    assert_eq!(
        alice.last("bob").map(|message| &message.encryption),
        Some(&None)
    );
}

#[test]
fn a_reconnect_resumes_and_a_restart_resumes_on_the_next_message() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.client.handle_disconnected();
    alice.connect(ECHO);
    relay(&mut alice, &mut bob, ECHO);
    alice.say("bob", "after the reconnect");
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(bob.last_text("alice"), Some("after the reconnect"));

    let mut alice = Person::new("alice", 9, alice.saved.clone().expect("saved"));
    alice.connect(ECHO);
    bob.say("alice", "you cannot open this");
    relay(&mut alice, &mut bob, ECHO);
    let lost = alice.last("bob").expect("shown");
    assert_eq!(lost.text, "");
    assert_eq!(lost.encryption, Some(MessageEncryption::Unreadable));
    assert!(alice.is_live() && bob.is_live());
    bob.say("alice", "and now you can");
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(alice.last_text("bob"), Some("and now you can"));
}

/// Two people come back to a server that went away, each at its own moment counted from then. A line
/// takes `delay_ms` to arrive, and gets a 401 when its reader is still away by then.
fn come_back(people: &mut [Person; 2], back_ms: [u64; 2], delay_ms: u64) {
    const STEP_MS: usize = 250;
    for person in people.iter_mut() {
        person.client.handle_disconnected();
        person.take_lines();
    }
    let mut under_way = Vec::<(u64, usize, RawMessage)>::new();
    let [alice_ms, bob_ms] = back_ms;
    for at_ms in (0..alice_ms.max(bob_ms) + 60_000).step_by(STEP_MS) {
        for (person, back_ms) in people.iter_mut().zip(back_ms) {
            if back_ms == at_ms {
                person.connect(ECHO);
            }
        }
        for (_, who, line) in under_way.extract_if(.., |(due_ms, ..)| *due_ms <= at_ms) {
            let [alice, bob] = &mut *people;
            let (from, to, to_ms) = if who == 0 {
                (alice, bob, bob_ms)
            } else {
                (bob, alice, alice_ms)
            };
            if to_ms <= at_ms || line.is("PING") {
                deliver(from, to, line, from.sent.len(), ECHO);
            } else if line.param(0) == Some(to.nick.as_str()) {
                from.feed(&format!(":srv 401 {} {} :No such nick", from.nick, to.nick));
            }
        }
        for (who, person) in people.iter_mut().enumerate() {
            let lines = person.take_lines().into_iter();
            under_way.extend(lines.map(|line| (at_ms + delay_ms, who, line)));
            person.wait(STEP_MS as u64);
        }
    }
}

#[test]
fn a_chat_is_encrypted_again_however_much_later_the_other_one_comes_back() {
    let mut open = Vec::new();
    for delay_ms in [0, 1_000] {
        for gap_ms in (0..=30_000).step_by(1_000) {
            for back_ms in [[0, gap_ms], [gap_ms, 0]] {
                let mut people: [Person; 2] = pair(ECHO).into();
                come_back(&mut people, back_ms, delay_ms);
                if !people.iter().all(Person::is_live) {
                    open.push((back_ms, delay_ms));
                }
            }
        }
    }
    assert_eq!(open, []);
}

#[test]
fn an_offer_nobody_answers_wakes_the_host_when_it_runs_out() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(ECHO);
    alice.act("bob", EncryptionAction::Start);
    assert_eq!(alice.client.poll_timeout(), Some(20_000));
    alice.wait(20_000);
    assert_eq!(
        alice.state(),
        &EncryptionState::Stopped {
            reason: EncryptionProblem::NoResponse
        }
    );
}

#[test]
fn the_same_seed_twice_never_makes_the_same_key() {
    let mut alice = Person::unloaded("alice", 1);
    let (first, _) = sealed_file(&mut alice).expect("seeded");
    alice.client.seed_random([1; 32]);
    let (second, _) = sealed_file(&mut alice).expect("seeded");
    assert_ne!((first.key, first.nonce), (second.key, second.nonce));
}

#[test]
fn a_file_is_opened_by_the_person_it_was_for() {
    let (mut alice, mut bob) = pair(ECHO);
    let (file, upload) = sealed_file(&mut alice).expect("seeded");
    alice.send_file("bob", file.clone(), "look");
    relay(&mut alice, &mut bob, ECHO);
    for message in [bob.last("alice"), alice.last("bob")] {
        let message = message.expect("shown on both sides");
        assert_eq!(message.text, "look");
        let Some(MessageEncryption::File { file: received }) = &message.encryption else {
            panic!("carries a file");
        };
        assert_eq!(received, &file);
        assert_eq!(
            decrypt_file(&upload, received.key.expose(), &received.nonce),
            Ok(b"a photo".to_vec())
        );
    }
    alice.assert_never_sent("files.example");
}

#[test]
fn history_never_replaces_what_we_already_read() {
    let (mut alice, mut bob) = pair(ECHO);
    bob.say("alice", SECRET);
    let line = bob.take_lines().pop().expect("one frame");
    let value = line.tag("+obby.world/e2ee").expect("carries a frame");
    let raw = format!("msgid=h1;+obby.world/e2ee={value} :bob!u@h PRIVMSG alice :?obe2ee:");
    alice.feed(&format!("@{raw}"));
    assert_eq!(alice.last_text("bob"), Some(SECRET));
    alice.feed(":srv BATCH +1 chathistory bob");
    alice.feed(&format!("@batch=1;{raw}"));
    alice.feed("@batch=1;msgid=h2 :bob!u@h PRIVMSG alice :?obe2ee:");
    alice.feed("@batch=1;msgid=h3 :bob!u@h PRIVMSG alice :what the server put there");
    alice.feed(":srv BATCH -1");
    let messages = alice.messages("bob");
    let read = messages
        .iter()
        .find(|message| message.msgid.as_deref() == Some("h1"))
        .expect("still there");
    assert_eq!(read.text, SECRET);
    let lost = messages
        .iter()
        .find(|message| message.msgid.as_deref() == Some("h2"))
        .expect("shown");
    assert_eq!(lost.encryption, Some(MessageEncryption::Unreadable));
    let plain = messages
        .iter()
        .find(|message| message.msgid.as_deref() == Some("h3"))
        .expect("shown");
    assert_eq!(plain.encryption, Some(MessageEncryption::Unprotected));
}

#[test]
fn plain_text_beside_a_frame_is_shown_as_plain_text() {
    let (mut alice, mut bob) = pair(ECHO);
    bob.say("alice", SECRET);
    let mut line = bob.take_lines().pop().expect("one frame");
    line.source = Some(MessageSource::parse("bob!u@h"));
    line.params[1] = "read this instead".to_owned();
    alice.feed(&line.to_string());
    let shown = alice.last("bob").expect("shown");
    assert_eq!(shown.text, "read this instead");
    assert_eq!(shown.encryption, Some(MessageEncryption::Unprotected));
}

#[test]
fn channels_and_people_we_do_not_encrypt_with_see_no_difference() {
    let (mut alice, _) = pair(ECHO);
    alice.say("#room", "one\ntwo");
    alice.say("carol", "hi");
    alice.take_lines();
    for text in ["#room one", "#room two", "carol hi"] {
        let (target, text) = text.split_once(' ').expect("two words");
        assert!(
            alice
                .sent
                .iter()
                .any(|line| line.contains(&format!("PRIVMSG {target} {text}"))
                    || line.contains(&format!("PRIVMSG {target} :{text}"))),
            "{target} {text}"
        );
    }
    assert_eq!(alice.endings(), []);
}

#[test]
fn printing_a_client_and_its_events_shows_no_key() {
    let (alice, _) = pair(ECHO);
    let printed = format!("{:?} {:?}", alice.client, alice.events);
    let identity = alice.saved.expect("saved").identity.expect("has one");
    assert!(!printed.contains(identity.agreement_key.expose()));
    assert!(!printed.contains(identity.signing_key.expose()));
}

#[test]
fn a_server_that_calls_letters_channel_prefixes_changes_nothing() {
    for tokens in ["CHANTYPES=#b", "STATUSMSG=b@"] {
        let mut alice = Person::new("alice", 1, SavedKeys::default());
        alice.connect(ECHO);
        alice.feed(&format!(":srv 005 alice {tokens} :are supported"));
        alice.act("bob", EncryptionAction::Start);
        assert_eq!(alice.state(), &EncryptionState::Negotiating, "{tokens}");
        say_it_every_way(&mut alice, "bob");
        alice.assert_never_sent(SECRET);
    }
    let (mut alice, mut bob) = pair(ECHO);
    alice.feed(":srv 005 alice CHANTYPES=#a :are supported");
    bob.say("alice", SECRET);
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(alice.last_text("bob"), Some(SECRET));
}

#[test]
fn encrypting_with_what_is_no_person_is_refused() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(ECHO);
    for target in ["#room", "@#room", "bob,carol", "bob carol", ""] {
        let before = alice.events.len();
        alice.act(target, EncryptionAction::Start);
        let refused = Event::CommandRefused {
            command: "encryption".to_owned(),
            reason: Refusal::Invalid {
                argument: "nick".to_owned(),
            },
        };
        assert_eq!(alice.events[before..], [refused], "{target}");
    }
}

/// Alice, encrypting with two people whose nicks are one name under `rfc1459`.
fn alice_and_two_who_fold_together() -> (Person, Person, Person) {
    let [mut alice, mut bob, mut eve] =
        [("alice", 1), ("[bob]", 2), ("{bob}", 3)].map(|(nick, seed)| {
            let mut person = Person::new(nick, seed, SavedKeys::default());
            person.connect(ECHO);
            person
        });
    for other in [&mut eve, &mut bob] {
        let nick = other.nick.clone();
        alice.act(&nick, EncryptionAction::Start);
        relay(&mut alice, other, ECHO);
        other.accept("alice");
        relay(&mut alice, other, ECHO);
    }
    (alice, bob, eve)
}

#[test]
fn a_server_cannot_make_one_person_of_two() {
    let (mut alice, mut bob, mut eve) = alice_and_two_who_fold_together();
    alice.feed(":srv 005 alice CASEMAPPING=rfc1459 :are supported");
    alice.say("[bob]", SECRET);
    relay(&mut alice, &mut bob, ECHO);
    assert_eq!(bob.last_text("alice"), Some(SECRET));

    alice.client.handle_disconnected();
    alice.connect_with(ECHO, "rfc1459");
    let mut msgid = 900;
    let mut deliver_all = |alice: &mut Person| {
        for _ in 0..30 {
            alice.wait(1_000);
            for line in alice.take_lines() {
                let is_for_bob = line.param(0) == Some(&bob.nick);
                let to = if is_for_bob { &mut bob } else { &mut eve };
                msgid += 1;
                deliver(alice, to, line, msgid, ECHO);
            }
            for from in [&mut bob, &mut eve] {
                for line in from.take_lines() {
                    msgid += 1;
                    deliver(from, alice, line, msgid, ECHO);
                }
            }
        }
    };
    deliver_all(&mut alice);
    for _ in 0..2 {
        alice.say("{bob}", "for eve");
    }
    for _ in 0..2 {
        alice.say("[bob]", "for bob");
    }
    deliver_all(&mut alice);
    let heard = |person: &Person| -> Vec<String> {
        let texts = person.messages("alice").into_iter();
        texts.map(|message| message.text.clone()).collect()
    };
    assert_eq!(heard(&eve), ["for eve", "for eve"]);
    assert_eq!(heard(&bob), [SECRET, "for bob", "for bob"]);
}

#[test]
fn a_server_cannot_loosen_who_a_name_stands_for() {
    for is_stated in [true, false] {
        let mut alice = Person::new("alice", 1, SavedKeys::default());
        alice.connect_with(ECHO, "rfc1459");
        if !is_stated {
            alice = Person::new("alice", 1, SavedKeys::default());
            alice.client.handle_connected(true, alice.now());
            alice.feed(":srv 001 alice :hi");
            alice.feed(":srv 376 alice :End of message of the day.");
        }
        alice.act("{bob}", EncryptionAction::Start);
        alice.feed(":srv 005 alice CASEMAPPING=ascii :are supported");
        say_it_every_way(&mut alice, "[bob]");
        alice.assert_never_sent(SECRET);
    }
}

#[test]
fn a_comparison_counts_only_for_the_number_that_was_compared() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    let mut eve = Person::new("bob", 3, SavedKeys::default());
    for person in [&mut alice, &mut bob, &mut eve] {
        person.connect(ECHO);
    }
    bob.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut bob, ECHO);
    let compared = alice.shown();
    eve.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut eve, ECHO);
    alice.accept("bob");
    relay(&mut alice, &mut eve, ECHO);

    let verified = |verified| EncryptionState::Established {
        verified,
        peer_closed: false,
    };
    for (safety_number, is_verified) in [(compared, false), (alice.shown(), true)] {
        alice.act("bob", EncryptionAction::MarkVerified { safety_number });
        assert_eq!(alice.state(), &verified(is_verified));
    }
}

#[test]
fn starting_over_an_offer_shows_its_number_again_and_accepts_nothing() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    alice.connect(ECHO);
    bob.connect(ECHO);
    bob.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut bob, ECHO);
    let shown = alice.events.last().cloned();
    alice.act("bob", EncryptionAction::Start);
    assert_eq!(alice.state(), &EncryptionState::OfferReceived);
    assert_eq!(alice.events.last().cloned(), shown);
    assert_eq!(
        alice
            .events
            .iter()
            .filter(|event| Some(*event) == shown.as_ref())
            .count(),
        2
    );
    assert_eq!(alice.take_lines(), []);
}

#[test]
fn the_same_word_twice_is_two_messages_on_a_server_without_ids_and_times() {
    let (mut alice, mut bob) = pair(ECHO);
    let anonymous = |mut line: RawMessage| {
        line.source = Some(MessageSource::parse("bob!u@h"));
        line.tags.remove("label");
        line
    };
    for _ in 0..2 {
        bob.say("alice", "yes");
    }
    for line in bob.take_lines() {
        alice.feed(&anonymous(line).to_string());
    }
    assert_eq!(alice.messages("bob").len(), 2);

    bob.wait(20_000);
    for _ in 0..2 {
        bob.say("alice", "yes");
    }
    alice.feed(":srv BATCH +1 chathistory bob");
    for line in bob.take_lines() {
        let mut line = anonymous(line);
        line.tags.set(MessageTag::new("batch", "1"));
        line.tags
            .set(MessageTag::new("time", "2026-12-30T10:00:00.000Z"));
        alice.feed(&line.to_string());
    }
    alice.feed(":srv BATCH -1");
    let page = alice.pages().pop().expect("a page");
    let texts: Vec<_> = page.iter().map(|message| message.text.as_str()).collect();
    assert_eq!(texts, ["yes", "yes"]);
    assert_eq!(alice.messages("bob").len(), 4);
}

#[test]
fn a_memo_is_a_text_to_a_person() {
    let (mut alice, _) = pair(ECHO);
    let memos = [
        format!("MEMO SEND bob :{SECRET}"),
        format!("memoserv rsend Bob :{SECRET}"),
        format!("MS :SEND bob {SECRET}"),
        format!("MEMO SEND carol,bob :{SECRET}"),
    ];
    for memo in &memos {
        alice.write(memo.clone());
    }
    alice.take_lines();
    alice.assert_never_sent(SECRET);
    let handed_back = alice.handed_back();
    assert_eq!(handed_back.len(), memos.len());
    let refused = |nick| (nick, SECRET, WithheldReason::NotEncryptable);
    assert_eq!(handed_back, ["bob", "Bob", "bob", "bob"].map(refused));
    alice.write(format!("MEMO SEND carol :{SECRET}"));
    alice.write("MEMO LIST");
    assert_eq!(alice.take_lines().len(), 2);
}

#[test]
fn no_text_outlives_the_connection_it_was_written_for() {
    let (mut alice, _) = pair(NO_ECHO);
    alice.write(format!("PRIVMSG bob :{SECRET}"));
    alice.say("bob", SECRET);
    alice.client.handle_disconnected();
    alice.collect();
    let lost = ("bob", SECRET, WithheldReason::Unconfirmed);
    assert_eq!(alice.handed_back(), [lost]);
    assert_eq!(alice.endings().len(), 1);
    assert_eq!(alice.last("bob"), None, "nothing shows as sent");

    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect(ECHO);
    alice.client.handle_disconnected();
    alice.write(format!("PRIVMSG bob :{SECRET}"));
    alice.act("bob", EncryptionAction::Start);
    alice.client.handle_connected(true, alice.now());
    let lines = alice.take_lines();
    assert!(lines.first().is_some_and(|line| line.is("CAP")));
    alice.assert_never_sent(SECRET);
}

#[test]
fn our_own_text_stays_in_its_chat_after_our_own_nick_change() {
    for caps in [ECHO, NO_ECHO] {
        let (mut alice, mut bob) = pair(caps);
        for person in [&mut alice, &mut bob] {
            person.feed(":alice!u@h NICK bobby");
        }
        alice.nick = "bobby".to_owned();
        relay(&mut alice, &mut bob, caps);
        alice.say("bob", SECRET);
        relay(&mut alice, &mut bob, caps);
        let own = alice.last("bob").expect("shown");
        assert_eq!(
            (own.own, own.sender.as_str(), own.text.as_str()),
            (true, "bobby", SECRET)
        );
        assert_eq!(alice.messages("alice").len(), 0);
        assert_eq!(bob.last_text("bobby"), Some(SECRET));
    }
}

#[test]
fn an_empty_store_never_takes_the_place_of_the_identity_we_have() {
    let (mut alice, _) = pair(ECHO);
    let (number, saved) = (alice.client.safety_number(), alice.saved.take());
    assert!(number.is_some());
    alice.client.load_keys(SavedKeys::default());
    alice.collect();
    assert_eq!(alice.client.safety_number(), number);
    assert_eq!(alice.saved, saved, "the host stores it again");
}

/// A file whose description takes two lines, as bob would send them to alice.
fn two_halves(bob: &mut Person) -> Option<Vec<RawMessage>> {
    let (mut file, _) = sealed_file(bob)?;
    file.url.push_str(&"x".repeat(500));
    bob.send_file("alice", file, "");
    let mut lines = bob.take_lines();
    for (index, line) in lines.iter_mut().enumerate() {
        line.source = Some(MessageSource::parse("bob!u@h"));
        line.tags.remove("label");
        line.tags.set(MessageTag::new("batch", "1"));
        line.tags.set(MessageTag::new("msgid", format!("h{index}")));
    }
    (lines.len() == 2).then_some(lines)
}

#[test]
fn a_part_of_a_message_in_history_shows_as_one_we_cannot_read() {
    for is_split in [false, true] {
        let (mut alice, mut bob) = pair(ECHO);
        let halves = two_halves(&mut bob).expect("two lines");
        let pages = if is_split {
            // the newest page comes first
            vec![vec![&halves[1]], vec![&halves[0]]]
        } else {
            vec![vec![&halves[0]]]
        };
        for page in &pages {
            alice.feed(":srv BATCH +1 chathistory bob");
            for line in page {
                alice.feed(&line.to_string());
            }
            alice.feed(":srv BATCH -1");
        }
        let shown = alice.pages();
        assert_eq!(shown.len(), pages.len());
        let rows: usize = shown.iter().map(|page| page.len()).sum();
        assert!(rows >= 1, "something says that a message is there");
        let is_told =
            |message: &&ChatMessage| message.encryption != Some(MessageEncryption::Encrypted);
        assert!(
            shown
                .iter()
                .copied()
                .flatten()
                .all(|message| is_told(&message))
        );
        assert!(
            shown[0]
                .iter()
                .all(|message| message.encryption == Some(MessageEncryption::Unreadable))
        );
    }
}

#[test]
fn a_whole_message_and_a_handshake_in_history_leave_no_row_behind() {
    let (mut alice, mut bob) = pair(ECHO);
    let halves = two_halves(&mut bob).expect("two lines");
    alice.feed(":srv BATCH +1 chathistory bob");
    for line in &halves {
        alice.feed(&line.to_string());
    }
    alice.feed("@batch=1;+obby.world/e2ee=c.x :bob!u@h TAGMSG alice");
    alice.feed(":srv BATCH -1");
    let page = alice.pages().pop().expect("a page");
    assert_eq!(page.len(), 1);
    assert!(matches!(
        page[0].encryption,
        Some(MessageEncryption::File { .. })
    ));
}

#[test]
fn printing_what_we_send_shows_neither_text_nor_file() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let (mut file, _) = sealed_file(&mut alice).expect("seeded");
    file.name = SECRET.to_owned();
    let options = SendOptions {
        file: Some(file.clone()),
        ..SendOptions::default()
    };
    let send = Command::Send {
        id: 1,
        target: "bob".to_owned(),
        text: SECRET.into(),
        options,
    };
    let raw = Command::SendRawLine {
        line: format!("PRIVMSG bob :{SECRET}").into(),
    };
    let printed = format!("{file:?} {send:?} {raw:?}");
    assert!(!printed.contains(SECRET), "{printed}");
    assert!(!printed.contains("files.example"), "{printed}");
    assert!(printed.contains("size: 7"), "{printed}");
}

#[test]
fn starting_with_keys_nobody_could_read_is_refused() {
    let mut alice = Person::new("alice", 1, SavedKeys::malformed());
    alice.connect(ECHO);
    let before = alice.events.len();
    alice.act("bob", EncryptionAction::Start);
    let refused = Event::CommandRefused {
        command: "encryption".to_owned(),
        reason: Refusal::KeysUnavailable,
    };
    assert_eq!(alice.events[before..], [refused]);
    say_it_every_way(&mut alice, "bob");
    alice.assert_never_sent(SECRET);
}

#[test]
fn our_echo_in_another_chat_is_not_the_text_we_sent() {
    let (mut alice, _) = pair(ECHO);
    alice.say("bob", SECRET);
    alice.write(format!("PRIVMSG bob :{SECRET}"));
    for mut line in alice.take_lines() {
        line.source = Some(MessageSource::parse("alice!u@h"));
        line.tags.remove("label");
        line.params[0] = "mallory".to_owned();
        alice.feed(&line.to_string());
    }
    assert!(
        alice
            .messages("mallory")
            .iter()
            .all(|message| message.text.is_empty())
    );
}

#[test]
fn a_rename_between_two_spellings_leaves_the_one_we_encrypt_with_encrypted() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect_with(ECHO, "rfc1459");
    alice.act("{bob}", EncryptionAction::Start);
    alice.feed(":{bob}!u@h NICK [bob]");
    say_it_every_way(&mut alice, "[bob]");
    alice.client.handle_disconnected();
    alice.connect(ECHO);
    say_it_every_way(&mut alice, "{bob}");
    alice.assert_never_sent(SECRET);
}

#[test]
fn starting_encryption_protects_the_spelling_the_user_started_it_with() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect_with(ECHO, "rfc1459");
    let mut bob = Person::new("{bob}", 2, SavedKeys::default());
    bob.connect(ECHO);
    bob.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut bob, ECHO);
    alice.accept("{bob}");
    alice.act("{bob}", EncryptionAction::End);
    alice.act("[bob]", EncryptionAction::Start);
    alice.client.handle_disconnected();
    alice.connect(ECHO);
    say_it_every_way(&mut alice, "[bob]");
    alice.assert_never_sent(SECRET);
}

#[test]
fn loading_keys_again_keeps_both_people_a_server_takes_for_one() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    for nick in ["[bob]", "{bob}"] {
        alice.connect(ECHO);
        alice.act(nick, EncryptionAction::Start);
        alice.client.handle_disconnected();
    }
    alice.connect_with(ECHO, "rfc1459");
    alice.client.load_keys(SavedKeys::default());
    alice.client.handle_disconnected();
    alice.connect(ECHO);
    for nick in ["[bob]", "{bob}"] {
        say_it_every_way(&mut alice, nick);
    }
    alice.assert_never_sent(SECRET);
}

#[test]
fn a_person_the_loaded_keys_do_not_name_shows_no_number_any_more() {
    let (mut alice, _) = pair(ECHO);
    alice.act("bob", EncryptionAction::End);
    alice.events.clear();
    alice.client.load_keys(SavedKeys::default());
    alice.collect();
    let nothing = Event::EncryptionChanged {
        nick: "bob".to_owned(),
        state: EncryptionState::None,
        safety_number: None,
    };
    assert!(alice.events.contains(&nothing));
}

#[test]
fn the_keys_to_store_are_one_event_however_often_they_changed() {
    let (mut alice, _) = pair(ECHO);
    let names = |n: usize| match n {
        0 => "bob".to_owned(),
        n => format!("bob{n}"),
    };
    alice.events.clear();
    for n in 0..500 {
        let rename = format!(":{}!u@h NICK {}\r\n", names(n), names(n + 1));
        alice.client.handle_bytes(rename.as_bytes(), alice.now());
    }
    alice.collect();
    let is_keys = |event: &&Event| matches!(event, Event::KeysChanged { .. });
    assert_eq!(alice.events.iter().filter(is_keys).count(), 1);
    let saved = alice.saved.as_ref().expect("saved");
    assert!(saved.peers.iter().any(|peer| peer.nick == "bob500"));
}

#[test]
fn every_name_of_a_chat_we_encrypt_stays_encrypted_with_or_without_a_key() {
    let mut keyless = Person::new("alice", 1, SavedKeys::default());
    keyless.connect(ECHO);
    keyless.act("bob", EncryptionAction::Start);
    for mut alice in [pair(ECHO).0, keyless] {
        alice.feed(":bob!u@h NICK robert");
        alice.feed(":robert!u@h NICK rob");
        for name in ["bob", "robert"] {
            say_it_every_way(&mut alice, name);
        }
        alice.assert_never_sent(SECRET);
    }
}

#[test]
fn a_text_we_hold_back_makes_no_line_at_all() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    alice.connect("message-tags");
    alice.act("bob", EncryptionAction::Start);
    alice.take_lines();
    alice.say("bob", SECRET);
    assert_eq!(alice.take_lines(), []);
}

fn forget(person: &mut Person, nick: &str) {
    let newest = person.messages(nick).last().map(|message| message.key);
    let forget = Command::ForgetConversation {
        nick: nick.into(),
        newest,
    };
    person.client.send(forget, person.now());
    person.collect();
}

/// The one chat we have, and how far it is encrypted.
fn chat(person: &Person) -> Option<EncryptionState> {
    let targets = person.client.targets();
    assert!(targets.len() <= 1, "{targets:?}");
    targets.into_iter().next().map(|target| target.encryption)
}

#[test]
fn an_offer_waits_for_an_answer_in_a_chat_we_let_go_of() {
    let mut alice = Person::new("alice", 1, SavedKeys::default());
    let mut bob = Person::new("bob", 2, SavedKeys::default());
    alice.connect(ECHO);
    bob.connect(ECHO);
    bob.say("alice", "hello");
    bob.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut bob, ECHO);
    forget(&mut alice, "bob");
    assert_eq!(alice.messages("bob").len(), 0);
    assert_eq!(chat(&alice), Some(EncryptionState::OfferReceived));
    alice.accept("bob");
    relay(&mut alice, &mut bob, ECHO);
    assert!(alice.is_live() && bob.is_live());
}

#[test]
fn a_changed_key_waits_for_a_decision_in_a_chat_we_let_go_of() {
    let (mut alice, mut bob) = pair(ECHO);
    alice.say("bob", "hello");
    relay(&mut alice, &mut bob, ECHO);
    let mut other = Person::new("bob", 9, SavedKeys::default());
    other.connect(ECHO);
    other.act("alice", EncryptionAction::Start);
    relay(&mut alice, &mut other, ECHO);
    let is_changed = |state| matches!(state, Some(EncryptionState::KeyChanged { .. }));
    assert!(is_changed(chat(&alice)));
    alice.say("bob", SECRET);
    forget(&mut alice, "bob");
    alice.say("bob", SECRET);
    assert_eq!(alice.refusals().len(), 2);
    assert_eq!(alice.messages("bob").len(), 0);
    assert!(is_changed(chat(&alice)));
    relay(&mut alice, &mut other, ECHO);
    alice.assert_never_sent(SECRET);
}

#[test]
fn an_encrypted_message_on_its_way_does_not_bring_a_forgotten_chat_back() {
    for caps in [ECHO, NO_ECHO] {
        let (mut alice, mut bob) = pair(caps);
        alice.say("bob", SECRET);
        forget(&mut alice, "bob");
        relay(&mut alice, &mut bob, caps);
        assert_eq!(bob.last_text("alice"), Some(SECRET));
        alice.assert_all_arrived();
        assert_eq!(alice.messages("bob").len(), 0);
        assert!(matches!(
            chat(&alice),
            Some(EncryptionState::Established { .. })
        ));
        bob.say("alice", "still here");
        relay(&mut alice, &mut bob, caps);
        assert_eq!(alice.last_text("bob"), Some("still here"));
    }
}
