//! The state machine, driven by two people who exchange nothing but frames.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use obby_proto::Casemapping;

use super::chats::{
    Body, Carrier, Chats, Env, MAX_FILE_TEXT_BYTES, MAX_TEXT_BYTES, Opened, Output, WithheldReason,
};
use super::peer::{EncryptionAction, EncryptionProblem, EncryptionState};
use super::saved::{KeysProblem, SavedKeys, SavedPeer};
use super::wire::{Frame, Value};
use super::{
    base64_encode,
    file::{EncryptedFile, descriptor},
};
use crate::random::Random;
use crate::secret::Secret;

const LIVE: EncryptionState = EncryptionState::Established {
    verified: false,
    peer_closed: false,
};
const CLOSED_BY_THEM: EncryptionState = EncryptionState::Established {
    verified: false,
    peer_closed: true,
};
type Sealed = Result<Vec<String>, WithheldReason>;

const NOT_READY: Sealed = Err(WithheldReason::NotReady);

fn stopped(reason: EncryptionProblem) -> EncryptionState {
    EncryptionState::Stopped { reason }
}

/// One person: their side of the chat, the frames they want to send, what their host was told.
struct Side {
    chats: Chats,
    random: Option<Random>,
    blocked: Option<EncryptionProblem>,
    now_ms: u64,
    out: Vec<String>,
    state: EncryptionState,
    safety_number: Option<String>,
    states: Vec<EncryptionState>,
    saved: Option<SavedKeys>,
    rejected: Option<KeysProblem>,
    lost: usize,
}

impl Side {
    fn new(seed: u8) -> Self {
        let mut side = Self::with_keys(seed, SavedKeys::default());
        side.saved = None;
        side
    }

    fn with_keys(seed: u8, saved: SavedKeys) -> Self {
        let mut side = Self::unloaded(seed);
        side.chats.load(saved);
        side.settle();
        side
    }

    fn unloaded(seed: u8) -> Self {
        Self {
            chats: Chats::new(),
            random: Some(Random::seeded([seed; 32])),
            blocked: None,
            now_ms: 1_000_000,
            out: Vec::new(),
            state: EncryptionState::None,
            safety_number: None,
            states: Vec::new(),
            saved: None,
            rejected: None,
            lost: 0,
        }
    }

    fn run<T>(&mut self, act: impl FnOnce(&mut Chats, &mut Env<'_>) -> T) -> T {
        let mut env = Env {
            now_ms: self.now_ms,
            casemapping: Casemapping::Rfc1459,
            random: self.random.as_mut(),
            blocked: self.blocked,
        };
        let result = act(&mut self.chats, &mut env);
        self.settle();
        result
    }

    fn settle(&mut self) {
        for output in self.chats.drain() {
            match output {
                Output::Send { values, .. } => self.out.extend(values),
                Output::Changed {
                    state,
                    safety_number,
                    ..
                } => {
                    self.states.push(state.clone());
                    self.state = state;
                    self.safety_number = safety_number;
                }
                Output::KeysRejected(reason) => self.rejected = Some(reason),
                Output::Lost { .. } => self.lost += 1,
            }
        }
        self.saved = self.chats.take_changed_keys().or(self.saved.take());
    }

    /// Everyone talks to `peer`, so one side's name for the other never matters.
    fn act(&mut self, action: EncryptionAction) {
        self.run(|chats, env| chats.act("peer", action, env));
    }

    fn start(&mut self) {
        self.act(EncryptionAction::Start);
    }

    /// The number the user has in front of them.
    fn shown(&self) -> String {
        self.safety_number.clone().unwrap_or_default()
    }

    fn accept(&mut self) {
        let safety_number = self.shown();
        self.act(EncryptionAction::Accept { safety_number });
    }

    fn trust_new_key(&mut self) {
        let safety_number = self.shown();
        self.act(EncryptionAction::TrustNewKey { safety_number });
    }

    fn mark_verified(&mut self) {
        let safety_number = self.shown();
        self.act(EncryptionAction::MarkVerified { safety_number });
    }

    fn hear(&mut self, value: &str) -> Opened {
        let carrier = match Value::parse(value) {
            Value::Frame(frame) if !frame.is_message() => Carrier::Control,
            _ => Carrier::Message,
        };
        self.run(|chats, env| chats.receive("peer", value, carrier, false, env))
    }

    fn say(&mut self, text: &str) -> Sealed {
        self.run(|chats, env| chats.seal("peer", Body::Text(text), env))
    }

    fn may_say_it_openly(&self) -> bool {
        !self.chats.is_withheld("peer", Casemapping::Rfc1459)
    }

    fn sealed(&mut self, text: &str) -> String {
        match self.say(text) {
            Ok(mut values) if values.len() == 1 => values.remove(0),
            other => panic!("expected one frame, got {other:?}"),
        }
    }

    fn wait(&mut self, ms: u64) {
        self.now_ms += ms;
        self.run(|chats, env| chats.expire(env));
    }

    fn reconnect(&mut self) {
        self.chats.disconnected();
        self.settle();
        self.run(Chats::connected);
    }

    fn restart(&mut self, seed: u8) {
        let saved = self.saved.clone().expect("something was saved");
        let now_ms = self.now_ms;
        *self = Self::with_keys(seed, saved.clone());
        self.saved = Some(saved);
        self.now_ms = now_ms;
    }
}

/// Carry control frames both ways until nobody has anything left to say.
fn exchange(alice: &mut Side, bob: &mut Side) {
    for _ in 0..20 {
        let (from_alice, from_bob) = (
            core::mem::take(&mut alice.out),
            core::mem::take(&mut bob.out),
        );
        if from_alice.is_empty() && from_bob.is_empty() {
            return;
        }
        for value in from_alice {
            bob.hear(&value);
        }
        for value in from_bob {
            alice.hear(&value);
        }
    }
    panic!("the two sides never settle");
}

fn assert_they_can_talk(alice: &mut Side, bob: &mut Side) {
    let value = alice.sealed("to bob");
    assert_eq!(bob.hear(&value), Opened::Text("to bob".to_string()));
    let value = bob.sealed("to alice");
    assert_eq!(alice.hear(&value), Opened::Text("to alice".to_string()));
}

fn encrypted_pair() -> (Side, Side) {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    bob.accept();
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    (alice, bob)
}

/// An offer, an answer, a refusal and a close that nobody asked for, signed by a stranger.
fn unasked_frames() -> Vec<String> {
    let (mut mallory, mut helper) = (Side::new(66), Side::new(67));
    mallory.start();
    let init = mallory.out.remove(0);
    helper.hear(&init);
    helper.accept();
    let accept = helper.out.remove(0);
    alloc::vec![
        init,
        accept,
        Frame::Reject.to_value(),
        Frame::Close.to_value()
    ]
}

#[test]
fn a_chat_nobody_asked_to_encrypt_stays_as_it_was() {
    let alice = Side::new(1);
    assert!(alice.may_say_it_openly());
    assert!(alice.out.is_empty() && alice.states.is_empty() && alice.saved.is_none());
}

#[test]
fn an_offer_and_an_accept_make_a_chat_both_can_read() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    assert_eq!(alice.state, EncryptionState::Negotiating);
    exchange(&mut alice, &mut bob);
    assert_eq!(bob.state, EncryptionState::OfferReceived);
    assert_eq!(bob.safety_number, alice.chats.safety_number());

    bob.accept();
    assert_eq!(bob.state, EncryptionState::Negotiating, "nothing is proved");
    assert_eq!(bob.say("early"), NOT_READY);
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    assert_eq!(alice.safety_number, bob.chats.safety_number());
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn an_offer_does_not_stop_somebody_who_never_asked_for_one() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    assert!(bob.may_say_it_openly());
    bob.act(EncryptionAction::Reject);
    assert_eq!(bob.state, EncryptionState::None);
    exchange(&mut alice, &mut bob);
    assert_eq!(alice.state, stopped(EncryptionProblem::Rejected));
    assert_eq!(alice.say("hi"), NOT_READY, "alice asked for encryption");
}

#[test]
fn only_ending_encryption_returns_a_chat_to_plain_text() {
    let (mut alice, _) = encrypted_pair();
    let safety_number = alice.shown();
    for action in [
        EncryptionAction::Reject,
        EncryptionAction::Accept {
            safety_number: safety_number.clone(),
        },
        EncryptionAction::TrustNewKey {
            safety_number: safety_number.clone(),
        },
        EncryptionAction::MarkVerified { safety_number },
        EncryptionAction::Start,
    ] {
        let tried = alloc::format!("{action:?}");
        alice.act(action);
        assert!(alice.say("hi").is_ok(), "{tried}");
    }
    alice.act(EncryptionAction::End);
    assert_eq!(alice.state, EncryptionState::None);
    assert!(alice.may_say_it_openly());
    assert_eq!(alice.out, [Frame::Close.to_value()]);
}

#[test]
fn nothing_unasked_ends_or_replaces_a_live_chat() {
    let (mut alice, mut bob) = encrypted_pair();
    let [_, accept, reject, close] = unasked_frames().try_into().expect("four frames");
    alice.hear(&accept);
    alice.hear(&reject);
    assert_eq!(alice.state, LIVE);
    assert_eq!(alice.out, [""; 0]);
    alice.hear(&close);
    assert_eq!(alice.state, CLOSED_BY_THEM, "the claim is shown");
    let value = bob.sealed("I never said that");
    assert!(matches!(alice.hear(&value), Opened::Text(_)));
    assert_eq!(alice.state, LIVE, "a message that opens disproves it");
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn nothing_is_sent_into_a_session_they_say_is_closed() {
    let (mut alice, mut bob) = encrypted_pair();
    let missed = bob.sealed("sent before the close");
    bob.act(EncryptionAction::End);
    exchange(&mut alice, &mut bob);
    assert_eq!(alice.state, CLOSED_BY_THEM);
    let replayed =
        alice.run(|chats, env| chats.receive("peer", &missed, Carrier::Message, true, env));
    assert!(matches!(replayed, Opened::Text(_)));
    assert_eq!(alice.state, CLOSED_BY_THEM, "it was sent before the close");

    assert_eq!(alice.say("hi"), NOT_READY);
    exchange(&mut alice, &mut bob);
    assert_eq!(
        bob.state,
        EncryptionState::OfferReceived,
        "alice offers again"
    );
    bob.accept();
    exchange(&mut alice, &mut bob);
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn nothing_is_sent_while_a_new_session_waits_for_its_proof() {
    let (mut alice, mut bob) = encrypted_pair();
    bob.reconnect();
    alice.hear(&bob.out.remove(0));
    assert_eq!(alice.state, EncryptionState::Negotiating);
    assert_eq!(alice.say("which session is this for"), NOT_READY);
    exchange(&mut alice, &mut bob);
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn a_live_chat_is_never_answered_with_a_refusal() {
    let (mut alice, _) = encrypted_pair();
    alice.hear(&unasked_frames().remove(0));
    alice.act(EncryptionAction::Reject);
    assert_eq!(alice.state, LIVE);
    let newer = base64_encode(r#"{"t":"init","v":2}"#);
    alice.run(|chats, env| chats.receive("peer", &newer, Carrier::Control, false, env));
    assert_eq!(alice.out, [""; 0]);
}

#[test]
fn history_opens_in_every_session_a_live_message_opens_in() {
    let (mut alice, mut bob) = encrypted_pair();
    let before = bob.sealed("before");
    let replay = |side: &mut Side, value: &str| {
        side.run(|chats, env| chats.receive("peer", value, Carrier::Message, true, env))
    };
    bob.reconnect();
    exchange(&mut alice, &mut bob);
    assert_eq!(
        replay(&mut alice, &before),
        Opened::Text("before".to_string())
    );

    bob.reconnect();
    alice.hear(&bob.out.remove(0));
    bob.hear(&alice.out.remove(0));
    let first = bob.sealed("first in the new one");
    let opened = replay(&mut alice, &first);
    assert_eq!(opened, Opened::Text("first in the new one".to_string()));
    assert_eq!(alice.state, LIVE);
}

#[test]
fn an_old_offer_played_back_leaves_the_live_chat_working() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    let offer = alice.out.first().cloned().expect("an offer");
    exchange(&mut alice, &mut bob);
    bob.accept();
    exchange(&mut alice, &mut bob);

    assert_eq!(bob.hear(&offer), Opened::Nothing);
    bob.out.clear();
    let value = alice.sealed("still here");
    assert_eq!(bob.hear(&value), Opened::Text("still here".to_string()));
    bob.wait(20_000);
    assert_eq!(bob.state, LIVE);
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn an_offer_with_a_broken_signature_is_as_if_it_never_came() {
    let mut alice = Side::new(1);
    alice.start();
    let Value::Frame(Frame::Init(mut bundle)) = Value::parse(&alice.out.remove(0)) else {
        panic!("an offer");
    };
    bundle.opk = [9; 32];
    let mut bob = Side::new(2);
    bob.hear(&Frame::Init(bundle).to_value());
    assert_eq!(bob.state, EncryptionState::None);
}

#[test]
fn our_own_offer_sent_back_to_us_is_ignored() {
    let mut alice = Side::new(1);
    alice.start();
    let offer = alice.out.remove(0);
    alice.wait(5_000);
    alice.hear(&offer);
    assert_eq!(alice.state, EncryptionState::Negotiating);
    assert_eq!(alice.out, [""; 0]);
}

#[test]
fn two_offers_that_cross_make_one_chat() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    bob.start();
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut alice, &mut bob);
}

/// Two people who started, the one with the lower key first.
fn both_offering() -> (Side, Side) {
    let (mut first, mut second) = (Side::new(1), Side::new(2));
    first.start();
    second.start();
    lower_first(first, second)
}

fn lower_first(first: Side, second: Side) -> (Side, Side) {
    if first.chats.safety_number() < second.chats.safety_number() {
        (first, second)
    } else {
        (second, first)
    }
}

#[test]
fn the_lower_key_keeps_its_offer_until_it_runs_out() {
    let (mut low, mut high) = both_offering();
    low.out.clear();
    low.wait(19_000);
    exchange(&mut low, &mut high);
    let negotiating = EncryptionState::Negotiating;
    assert_eq!((&low.state, &high.state), (&negotiating, &negotiating));

    low.wait(20_000);
    high.wait(20_000);
    high.start();
    exchange(&mut low, &mut high);
    assert_eq!((&low.state, &high.state), (&LIVE, &LIVE));
}

#[test]
fn an_offer_they_were_not_there_for_goes_out_again_once_we_hear_theirs() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.reconnect();
    bob.reconnect();
    let (mut low, mut high) = lower_first(alice, bob);
    assert_eq!((low.out.len(), high.out.len()), (1, 1));
    low.out.clear();
    exchange(&mut low, &mut high);
    let negotiating = EncryptionState::Negotiating;
    assert_eq!((&low.state, &high.state), (&negotiating, &negotiating));

    let next = low.chats.next_deadline().expect("we wait for them");
    low.wait(next - low.now_ms);
    assert_eq!(low.out.len(), 1);
    exchange(&mut low, &mut high);
    assert_eq!((&low.state, &high.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut low, &mut high);
}

#[test]
fn offers_that_cross_slowly_still_make_one_chat() {
    let (mut low, mut high) = both_offering();
    let mut late = core::mem::take(&mut low.out);
    low.hear(&high.out.remove(0));
    low.wait(3_000);
    late.append(&mut low.out);
    assert_eq!((late.len(), &late[0]), (2, &late[1]), "the same offer");
    for offer in late {
        high.hear(&offer);
    }
    assert_eq!(high.out.len(), 1, "one answer");
    exchange(&mut low, &mut high);
    assert_eq!((&low.state, &high.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut low, &mut high);
}

#[test]
fn an_answered_offer_never_goes_out_again() {
    let (mut low, mut high) = both_offering();
    exchange(&mut low, &mut high);
    low.wait(19_000);
    assert_eq!(low.out, [""; 0]);
}

#[test]
fn the_higher_key_gives_up_its_offer_for_theirs() {
    let (mut low, mut high) = both_offering();
    high.out.clear();
    high.wait(19_000);
    exchange(&mut low, &mut high);
    assert_eq!((&low.state, &high.state), (&LIVE, &LIVE));
}

#[test]
fn a_wait_starts_with_what_we_wait_for() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    bob.accept();
    for side in [&mut alice, &mut bob] {
        assert_eq!(side.chats.next_deadline(), Some(side.now_ms + 20_000));
        side.wait(19_999);
        assert_eq!(side.state, EncryptionState::Negotiating);
        side.wait(1);
        assert_eq!(side.state, stopped(EncryptionProblem::NoResponse));
        assert_eq!(side.chats.next_deadline(), None);
    }
}

#[test]
fn an_offer_nobody_answers_is_reported_and_a_late_answer_still_counts() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    alice.wait(20_000);
    assert_eq!(alice.state, stopped(EncryptionProblem::NoResponse));

    exchange(&mut alice, &mut bob);
    bob.accept();
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
}

#[test]
fn accepting_an_offer_the_other_side_gave_up_on_makes_a_new_one() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    alice.wait(60_000);
    bob.wait(60_000);
    bob.accept();
    let Value::Frame(Frame::Init(_)) = Value::parse(&bob.out[0]) else {
        panic!("a new offer");
    };
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
}

#[test]
fn an_answer_that_is_never_confirmed_never_shows_as_encrypted() {
    let (mut alice, mut bob) = (Side::new(1), Side::new(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    bob.accept();
    bob.wait(20_000);
    assert_eq!(bob.state, stopped(EncryptionProblem::NoResponse));
    assert!(!bob.states.contains(&LIVE));
}

#[test]
fn a_changed_key_stops_sending_until_the_user_decides() {
    let (mut alice, _) = encrypted_pair();
    let known = alice.safety_number.clone();
    let mut stranger = Side::new(50);
    stranger.start();
    alice.hear(&stranger.out.remove(0));
    assert_eq!(
        alice.state,
        EncryptionState::KeyChanged {
            previous_safety_number: known
        }
    );
    assert_eq!(alice.safety_number, stranger.chats.safety_number());
    assert_eq!(alice.say("hi"), Err(WithheldReason::KeyChanged));
    alice.start();
    assert_eq!(
        alice.say("hi"),
        Err(WithheldReason::KeyChanged),
        "starting again is no review"
    );

    alice.trust_new_key();
    exchange(&mut alice, &mut stranger);
    assert_eq!((&alice.state, &stranger.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut alice, &mut stranger);
}

#[test]
fn a_decision_counts_only_for_the_key_the_user_was_looking_at() {
    let (mut alice, mut first, mut second) = (Side::new(1), Side::new(2), Side::new(3));
    first.start();
    alice.hear(&first.out.remove(0));
    let seen = alice.shown();
    second.start();
    alice.hear(&second.out.remove(0));
    for safety_number in [seen, String::new(), "not a number".to_string()] {
        alice.act(EncryptionAction::Accept { safety_number });
        assert_eq!(alice.state, EncryptionState::OfferReceived);
    }
    alice.accept();
    exchange(&mut alice, &mut second);
    assert_eq!((&alice.state, &second.state), (&LIVE, &LIVE));

    let mut third = Side::new(4);
    third.start();
    alice.hear(&third.out.remove(0));
    let seen = alice.shown();
    let mut fourth = Side::new(5);
    fourth.start();
    alice.hear(&fourth.out.remove(0));
    alice.act(EncryptionAction::TrustNewKey {
        safety_number: seen,
    });
    assert!(matches!(alice.state, EncryptionState::KeyChanged { .. }));
    alice.trust_new_key();
    exchange(&mut alice, &mut fourth);
    assert_eq!((&alice.state, &fourth.state), (&LIVE, &LIVE));
}

#[test]
fn keeping_the_known_key_returns_to_the_chat_we_had() {
    let (mut alice, mut bob) = encrypted_pair();
    let mut stranger = Side::new(50);
    stranger.start();
    alice.hear(&stranger.out.remove(0));
    alice.act(EncryptionAction::Reject);
    assert_eq!(alice.state, LIVE);
    alice.out.clear();
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn an_answer_under_another_key_is_a_changed_key() {
    let (mut alice, _) = encrypted_pair();
    alice.reconnect();
    let mut stranger = Side::new(50);
    stranger.hear(&alice.out.remove(0));
    stranger.accept();
    alice.hear(&stranger.out.remove(0));
    assert!(matches!(alice.state, EncryptionState::KeyChanged { .. }));
    alice.trust_new_key();
    exchange(&mut alice, &mut stranger);
    assert_eq!((&alice.state, &stranger.state), (&LIVE, &LIVE));
}

#[test]
fn a_changed_key_is_no_longer_a_verified_one() {
    let (mut alice, _) = encrypted_pair();
    alice.mark_verified();
    assert!(alice.saved.as_ref().expect("saved").peers[0].verified);
    let mut stranger = Side::new(50);
    stranger.start();
    alice.hear(&stranger.out.remove(0));
    alice.mark_verified();
    alice.trust_new_key();
    assert!(!alice.saved.as_ref().expect("saved").peers[0].verified);
}

#[test]
fn a_reconnect_resumes_without_asking_anybody() {
    let (mut alice, mut bob) = encrypted_pair();
    let in_flight = bob.sealed("sent before you left");
    alice.chats.disconnected();
    alice.settle();
    assert_eq!(alice.state, stopped(EncryptionProblem::SessionLost));
    assert_eq!(alice.say("hi"), NOT_READY);
    alice.run(Chats::connected);
    assert_eq!(
        alice.hear(&in_flight),
        Opened::Text("sent before you left".to_string())
    );
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn a_message_that_crosses_with_the_resumption_still_opens() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.reconnect();
    let crossing = bob.sealed("sent before bob knew");
    bob.hear(&alice.out.remove(0));
    let accept = bob.out.remove(0);
    alice.hear(&accept);
    assert_eq!(alice.state, LIVE);
    let opened = alice.hear(&crossing);
    assert_eq!(opened, Opened::Text("sent before bob knew".to_string()));
    exchange(&mut alice, &mut bob);
    assert_they_can_talk(&mut alice, &mut bob);
    assert_eq!(alice.hear(&crossing), Opened::Unreadable, "it opens once");
}

#[test]
fn a_replaced_session_stops_reading_after_a_while() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.reconnect();
    let late = bob.sealed("much too late");
    bob.hear(&alice.out.remove(0));
    alice.hear(&bob.out.remove(0));
    alice.wait(60_000);
    assert_eq!(alice.hear(&late), Opened::Unreadable);
}

#[test]
fn both_sides_reconnecting_at_once_still_resume() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.reconnect();
    bob.reconnect();
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn a_restart_keeps_the_chat_encrypted_and_the_next_message_resumes_it() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.restart(9);
    assert_eq!(alice.state, stopped(EncryptionProblem::SessionLost));
    assert_eq!(alice.say("hi"), NOT_READY);
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn messages_we_cannot_read_make_one_offer_at_a_time() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.restart(9);
    let mut lose = |alice: &mut Side| {
        let value = bob.sealed("lost");
        assert_eq!(alice.hear(&value), Opened::Unreadable);
        alice.out.len()
    };
    assert_eq!((lose(&mut alice), lose(&mut alice)), (1, 1));
    alice.wait(20_000);
    assert_eq!((lose(&mut alice), lose(&mut alice)), (2, 2));
    alice.hear(&Frame::Reject.to_value());
    assert_eq!(lose(&mut alice), 2, "they said no");
    alice.start();
    exchange(&mut alice, &mut bob);
    assert_eq!((&alice.state, &bob.state), (&LIVE, &LIVE));
}

#[test]
fn an_unreadable_message_does_not_end_a_live_chat() {
    let (mut alice, mut bob) = encrypted_pair();
    let (_, mut other) = encrypted_pair();
    let forged = other.sealed("not yours");
    alice.random = Some(Random::seeded([77; 32]));
    let real = bob.sealed("real");
    let mut stray = Side::new(3);
    let _ = stray.hear(&forged);
    assert_eq!(alice.hear("%%%"), Opened::Unreadable);
    assert_eq!(alice.state, LIVE);
    assert_eq!(alice.hear(&real), Opened::Text("real".to_string()));
}

#[test]
fn somebody_we_hold_no_session_with_is_told_once() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.act(EncryptionAction::End);
    alice.out.clear();
    for _ in 0..3 {
        let value = bob.sealed("still here");
        assert_eq!(alice.hear(&value), Opened::Unreadable);
    }
    assert_eq!(alice.out, [Frame::Close.to_value()]);
    assert!(alice.may_say_it_openly());
}

#[test]
fn another_version_is_answered_once_and_ends_only_our_offer() {
    let newer = base64_encode(r#"{"t":"init","v":2}"#);
    let mut alice = Side::new(1);
    alice.start();
    alice.out.clear();
    let hear = |side: &mut Side| {
        side.run(|chats, env| chats.receive("peer", &newer, Carrier::Control, false, env))
    };
    hear(&mut alice);
    hear(&mut alice);
    assert_eq!(alice.out, [Frame::Reject.to_value()]);
    assert_eq!(alice.state, stopped(EncryptionProblem::UnsupportedVersion));

    let (mut alice, _) = encrypted_pair();
    hear(&mut alice);
    assert_eq!(alice.state, LIVE);
}

#[test]
fn history_opens_what_it_can_and_moves_nothing() {
    let (mut alice, mut bob) = encrypted_pair();
    let missed = bob.sealed("missed");
    let replay = |side: &mut Side, value: &str, carrier| {
        side.run(|chats, env| chats.receive("peer", value, carrier, true, env))
    };
    let opened = replay(&mut alice, &missed, Carrier::Message);
    assert_eq!(opened, Opened::Text("missed".to_string()));
    let again = replay(&mut alice, &missed, Carrier::Message);
    assert_eq!(again, Opened::Unreadable);
    for frame in unasked_frames() {
        assert_eq!(
            replay(&mut alice, &frame, Carrier::Control),
            Opened::Nothing
        );
    }
    assert_eq!(alice.state, LIVE);
    assert_eq!(alice.out, [""; 0]);
    assert_they_can_talk(&mut alice, &mut bob);
}

#[test]
fn a_nick_change_takes_the_chat_along_and_leaves_the_old_nick_closed() {
    let (mut alice, mut bob) = encrypted_pair();
    alice.run(|chats, env| chats.renamed("peer", "renamed", false, env));
    let to_new = alice.run(|chats, env| chats.seal("renamed", Body::Text("hi"), env));
    let Ok(values) = to_new else {
        panic!("still encrypted, got {to_new:?}");
    };
    assert_eq!(bob.hear(&values[0]), Opened::Text("hi".to_string()));
    assert_eq!(alice.say("to whoever took the nick"), NOT_READY);
}

#[test]
fn a_nick_we_know_under_another_key_has_to_be_reviewed() {
    let (mut alice, _) = encrypted_pair();
    let mut saved = alice.saved.clone().expect("saved");
    let mut other = SavedPeer {
        nick: "other".to_string(),
        encrypted: false,
        ..saved.peers[0].clone()
    };
    other.safety_number = Some("0000 ".repeat(8));
    saved.peers.push(other);
    alice.chats.load(saved);
    alice.run(|chats, env| chats.renamed("peer", "other", false, env));
    let sealed = alice.run(|chats, env| chats.seal("other", Body::Text("hi"), env));
    assert_eq!(sealed, Err(WithheldReason::KeyChanged));
}

#[test]
fn a_stranger_who_takes_a_friends_nick_cannot_pass_for_the_friend() {
    let (mut alice, _) = encrypted_pair();
    alice.mark_verified();
    let friend = alice.safety_number.clone();
    let mut stranger = Side::new(50);
    stranger.start();
    let offer = stranger.out.remove(0);
    alice.run(|chats, env| chats.receive("stranger", &offer, Carrier::Control, false, env));
    alice.run(|chats, env| chats.renamed("stranger", "peer", false, env));

    let changed = EncryptionState::KeyChanged {
        previous_safety_number: friend,
    };
    assert_eq!(alice.state, changed);
    assert_eq!(alice.safety_number, stranger.chats.safety_number());
    alice.accept();
    assert_eq!(alice.out, [""; 0], "an offer under another key is no offer");
    assert_eq!(alice.state, changed);
    assert_eq!(alice.say("hi"), Err(WithheldReason::KeyChanged));
}

#[test]
fn the_servers_spelling_of_a_nick_finds_the_same_chat() {
    let mut alice = Side::new(1);
    alice.run(|chats, env| chats.act("Bob[1]", EncryptionAction::Start, env));
    let sealed = alice.run(|chats, env| chats.seal("bob{1}", Body::Text("hi"), env));
    assert_eq!(sealed, NOT_READY);
}

#[test]
fn a_session_needs_a_seed_the_keys_and_a_server_that_carries_it() {
    let mut unseeded = Side::new(1);
    unseeded.random = None;
    unseeded.start();
    assert_eq!(unseeded.state, stopped(EncryptionProblem::NotSeeded));

    let mut unloaded = Side::unloaded(1);
    unloaded.start();
    assert_eq!(unloaded.state, stopped(EncryptionProblem::KeysUnavailable));
    assert!(unloaded.saved.is_none(), "a store we never read stays");

    let mut unsupported = Side::new(1);
    unsupported.blocked = Some(EncryptionProblem::UnsupportedServer);
    unsupported.start();
    assert_eq!(
        unsupported.state,
        stopped(EncryptionProblem::UnsupportedServer)
    );

    for side in [&mut unseeded, &mut unloaded, &mut unsupported] {
        assert_eq!(side.out, [""; 0]);
        assert_eq!(side.say("hi"), NOT_READY);
    }
}

#[test]
fn an_offer_without_keys_can_be_seen_and_not_accepted() {
    let (mut alice, mut bob) = (Side::new(1), Side::unloaded(2));
    alice.start();
    exchange(&mut alice, &mut bob);
    assert_eq!(bob.state, EncryptionState::OfferReceived);
    bob.accept();
    assert_eq!(bob.state, stopped(EncryptionProblem::KeysUnavailable));
    assert_eq!(bob.out, [""; 0]);
}

#[test]
fn keys_we_cannot_read_are_reported_and_send_nothing_private() {
    let (alice, _) = encrypted_pair();
    let good = alice.saved.expect("saved");
    let mut newer = good.clone();
    newer.version = 2;
    let mut damaged = good.clone();
    damaged.identity.as_mut().expect("saved").signing_key = Secret::from("nonsense");
    let mut damaged_pin = good.clone();
    damaged_pin.peers[0].safety_number = Some("nonsense".to_string());
    let mut lost = good;
    lost.identity = None;
    for (saved, problem) in [
        (newer, KeysProblem::UnsupportedVersion),
        (damaged, KeysProblem::Malformed),
        (damaged_pin, KeysProblem::Malformed),
        (lost, KeysProblem::IdentityMissing),
    ] {
        let mut side = Side::with_keys(9, saved);
        assert_eq!(side.rejected, Some(problem));
        let withheld = Err(WithheldReason::KeysUnavailable);
        assert_eq!(side.say("hi"), withheld);
        let to_other = side.run(|chats, env| chats.seal("anybody", Body::Text("hi"), env));
        assert_eq!(to_other, withheld);
        side.start();
        assert!(side.saved.is_none(), "nothing overwrites the store");
        assert_eq!(side.chats.safety_number(), None);

        side.run(Chats::reset_identity);
        assert!(side.saved.is_some() && side.chats.safety_number().is_some());
        assert_eq!(side.say("hi"), NOT_READY, "the chat is still encrypted");
    }
}

#[test]
fn an_identity_outlives_a_restart() {
    let (mut alice, _) = encrypted_pair();
    let number = alice.chats.safety_number();
    alice.restart(9);
    assert_eq!(alice.chats.safety_number(), number);
}

#[test]
fn what_has_no_encrypted_form_is_refused() {
    let (mut alice, _) = encrypted_pair();
    let sealed = alice.run(|chats, env| chats.seal("peer", Body::Other, env));
    assert_eq!(sealed, Err(WithheldReason::NotEncryptable));
}

/// A file whose description is this long.
fn send_file_described_in(side: &mut Side, bytes: usize) -> Sealed {
    let mut file = EncryptedFile {
        url: "https://files.example/".to_string(),
        key: Secret::from("a2V5"),
        nonce: "bm9uY2U=".to_string(),
        mime: "image/png".to_string(),
        name: "a.png".to_string(),
        size: 3,
    };
    let missing = bytes - descriptor(&file, None).len();
    file.url.push_str(&"x".repeat(missing));
    side.run(|chats, env| chats.seal("peer", Body::File(&file, None), env))
}

#[test]
fn a_text_takes_one_line_and_a_file_two_at_most() {
    let (mut alice, mut bob) = encrypted_pair();
    let text = "x".repeat(MAX_TEXT_BYTES);
    let one_line = alice.sealed(&text);
    assert_eq!(bob.hear(&one_line), Opened::Text(text.clone()));
    let too_long = Err(WithheldReason::TooLong);
    assert_eq!(alice.say(&(text + "x")), too_long);

    let Ok(values) = send_file_described_in(&mut alice, MAX_FILE_TEXT_BYTES) else {
        panic!("fits");
    };
    assert_eq!(values.len(), 2);
    assert_eq!(bob.hear(&values[0]), Opened::Nothing);
    assert!(matches!(bob.hear(&values[1]), Opened::File(..)));
    let sealed = send_file_described_in(&mut alice, MAX_FILE_TEXT_BYTES + 1);
    assert_eq!(sealed, too_long);
}

#[test]
fn a_long_message_whose_end_never_comes_is_reported() {
    let (mut alice, mut bob) = encrypted_pair();
    let Ok(values) = send_file_described_in(&mut alice, MAX_FILE_TEXT_BYTES) else {
        panic!("fits");
    };
    bob.hear(&values[0]);
    bob.chats.disconnected();
    bob.wait(29_999);
    assert_eq!(bob.lost, 0);
    bob.wait(1);
    assert_eq!(bob.lost, 1);

    for value in &values[1..] {
        let replay = |chats: &mut Chats, env: &mut Env<'_>| {
            chats.receive("peer", value, Carrier::Message, true, env)
        };
        bob.run(replay);
    }
    bob.wait(60_000);
    assert_eq!(bob.lost, 1, "the page before may hold the rest");
}

#[test]
fn a_file_goes_only_to_somebody_we_encrypt_with() {
    let file = EncryptedFile {
        url: "https://files.example/a.obb".to_string(),
        key: Secret::from("a2V5"),
        nonce: "bm9uY2U=".to_string(),
        mime: "image/png".to_string(),
        name: "a.png".to_string(),
        size: 3,
    };
    let send = |side: &mut Side| {
        side.run(|chats, env| chats.seal("peer", Body::File(&file, Some("look")), env))
    };
    assert_eq!(send(&mut Side::new(1)), NOT_READY);
    let (mut alice, mut bob) = encrypted_pair();
    let Ok(values) = send(&mut alice) else {
        panic!("encrypts");
    };
    assert_eq!(
        bob.hear(&values[0]),
        Opened::File(file.clone(), "look".to_string())
    );
}

#[test]
fn strangers_cannot_make_us_remember_or_answer_without_end() {
    let mut alice = Side::new(1);
    let mut stranger = Side::new(2);
    stranger.start();
    let offer = stranger.out.remove(0);
    for index in 0..500 {
        let nick = alloc::format!("stranger{index}");
        alice.run(|chats, env| chats.receive(&nick, &offer, Carrier::Control, false, env));
    }
    let answered: usize = (0..500)
        .map(|index| {
            let nick = alloc::format!("stranger{index}");
            alice.run(|chats, env| chats.act(&nick, EncryptionAction::Reject, env));
            core::mem::take(&mut alice.out).len()
        })
        .sum();
    assert_eq!(answered, 64);

    let (mut alice, mut bob) = encrypted_pair();
    for _ in 0..50 {
        bob.reconnect();
    }
    for offer in core::mem::take(&mut bob.out) {
        alice.hear(&offer);
    }
    assert!(alice.out.len() <= 5);
    alice.wait(20_000);
    assert_eq!(alice.state, LIVE);
}

#[test]
fn an_offer_that_others_push_out_is_withdrawn() {
    let (mut alice, mut stranger) = (Side::new(1), Side::new(2));
    stranger.start();
    let offer = stranger.out.remove(0);
    let mut waiting = Vec::new();
    for index in 0..70 {
        let nick = alloc::format!("stranger{index}");
        let mut env = Env {
            now_ms: alice.now_ms,
            casemapping: Casemapping::Rfc1459,
            random: alice.random.as_mut(),
            blocked: None,
        };
        let chats = &mut alice.chats;
        chats.receive(&nick, &offer, Carrier::Control, false, &mut env);
        for output in chats.drain() {
            let Output::Changed { nick, state, .. } = output else {
                panic!("nothing else happens, got {output:?}");
            };
            if state == EncryptionState::OfferReceived {
                waiting.push(nick);
            } else {
                assert_eq!(state, EncryptionState::None);
                waiting.retain(|held| *held != nick);
            }
        }
    }
    assert_eq!(waiting.len(), 64);
    assert_eq!(waiting.first().map(String::as_str), Some("stranger6"));
}

#[test]
fn a_nick_change_forgets_no_encrypted_chat_however_many_there_are() {
    let (alice, _) = encrypted_pair();
    let mut saved = alice.saved.expect("saved");
    let known = saved.peers[0].clone();
    saved.peers.extend((0..5_000).map(|index| SavedPeer {
        nick: alloc::format!("friend{index}"),
        ..known.clone()
    }));
    let mut alice = Side::with_keys(9, saved);
    alice.run(|chats, env| chats.renamed("peer", "renamed", false, env));
    assert_eq!(alice.say("hi"), NOT_READY);
    let sealed = alice.run(|chats, env| chats.seal("renamed", Body::Text("hi"), env));
    assert_eq!(sealed, NOT_READY);
}

#[test]
fn printing_the_state_shows_no_key() {
    let (alice, _) = encrypted_pair();
    let printed = alloc::format!("{:?} {:?}", alice.chats, alice.saved);
    let identity = alice.saved.expect("saved").identity.expect("saved");
    assert!(!printed.contains(identity.agreement_key.expose()));
    assert!(!printed.contains(identity.signing_key.expose()));
}
