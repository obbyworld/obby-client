//! Who we encrypt with, as a state machine: frames, commands and time go in, and frames, changes
//! and decrypted text come out.
//!
//! One rule decides about plain text, in [`Chats::seal`]: a chat the user asked to encrypt stays
//! that way until the user ends it. Losing a session, a refusal, a restart or anything a stranger
//! sends stops the chat and never opens it.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use obby_proto::Casemapping;

use super::file::{self, EncryptedFile};
use super::fragments::{Reassembler, Sender};
use super::handshake::{self, Bundle, Offer, Response};
use super::keys::{Fingerprint, Identity};
use super::peer::{
    EncryptionAction, EncryptionProblem, EncryptionState, Incoming, Link, Outgoing, Peer, Review,
    Unconfirmed,
};
use super::ratchet::RatchetMessage;
use super::saved::{KeysProblem, SAVED_KEYS_VERSION, SavedIdentity, SavedKeys};
use super::wire::{self, Frame, Value};
use crate::random::Random;

/// The longest text one message carries, which is what fits in one line once it is encrypted.
///
/// The web client drops a message that is not whole 30 seconds after its first line, and a server
/// can hold every line back for 20, so we never make a text wait for a second one.
pub(crate) const MAX_TEXT_BYTES: usize = 575;

/// The longest description of a file, which is what fits in two lines. It cannot become several
/// messages, and the address alone can take more than one line.
pub(super) const MAX_FILE_TEXT_BYTES: usize = 831;

/// How many people who only ever sent us a frame we remember at once.
const MAX_STRANGERS: usize = 64;

/// A person we know can change nick endlessly, and each name we know them by takes a place. Names
/// of an encrypted chat go past this, since forgetting one lets plain text out to it.
const MAX_PEERS: usize = 5_000;

/// How many old names of one person we keep encrypted that the user never wrote to. The user may write
/// to the last few before seeing the change of nick.
const MAX_PASSED_NAMES: usize = 10;

/// How many chats a reconnect offers to encrypt again at once. The others offer when used.
const RESUME_BURST: usize = 5;

/// What the state machine cannot know by itself.
pub(crate) struct Env<'a> {
    pub(crate) now_ms: u64,
    pub(crate) casemapping: Casemapping,
    pub(crate) random: Option<&'a mut Random>,
    /// Why a frame cannot be sent now, when it cannot.
    pub(crate) blocked: Option<EncryptionProblem>,
}

/// Something the client has to do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Output {
    /// Send these tag values in order, each on a line of its own without a body.
    Send {
        nick: String,
        values: Vec<String>,
    },
    Changed {
        nick: String,
        state: EncryptionState,
        safety_number: Option<String>,
    },
    /// A long message of theirs stopped arriving before its end.
    Lost {
        nick: String,
    },
    KeysRejected(KeysProblem),
}

/// The line a frame arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Carrier {
    /// A `TAGMSG`, which carries the handshake.
    Control,
    /// A `PRIVMSG`, which carries text and files.
    Message,
}

/// What a frame turned out to say to the user.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    Nothing,
    Text(String),
    /// A file, and the text beside it.
    File(EncryptedFile, String),
    Unreadable,
}

/// What somebody wants to send.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Body<'a> {
    Text(&'a str),
    File(&'a EncryptedFile, Option<&'a str>),
    /// Something with no encrypted form.
    Other,
}

/// Why a message was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum WithheldReason {
    /// The chat is encrypted and has no working session. We offered a new one.
    NotReady,
    /// The chat is not encrypted, and this must not go out as plain text: the host asked for that, or
    /// the user ended encryption while it waited its turn.
    NotEncrypted,
    /// They use another key, and the user has to review it first.
    KeyChanged,
    /// The saved keys could not be read, so we do not know which chats are encrypted.
    KeysUnavailable,
    /// It is too long to encrypt as one message.
    TooLong,
    /// It has no encrypted form, such as a notice or one line to several people.
    NotEncryptable,
    /// It went out encrypted and the server did not return it before the connection dropped, or
    /// before many others. It may have arrived.
    Unconfirmed,
}

enum Keys {
    NotLoaded,
    Rejected,
    /// Loaded, with no identity yet. The first session makes one.
    Fresh,
    Ready(Identity),
}

pub(crate) struct Chats {
    keys: Keys,
    peers: Vec<Peer>,
    fragments: Reassembler,
    outputs: Vec<Output>,
    unsaved: bool,
}

/// Who a nick means, of the people a server takes for the same.
///
/// Keys saved under one casemapping can name two people another one takes for one, and then an
/// encrypted chat has to win, and of two the one spelled the same.
fn pick<'a>(
    same: impl Iterator<Item = (usize, &'a Peer)>,
    nick: &str,
) -> Option<(usize, &'a Peer)> {
    same.max_by_key(|(index, peer)| {
        let is_exact = peer.nick == nick;
        (peer.protected, is_exact, core::cmp::Reverse(*index))
    })
}

impl fmt::Debug for Chats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chats")
            .field("peers", &self.peers.len())
            .finish_non_exhaustive()
    }
}

impl Chats {
    pub(crate) fn new() -> Self {
        Self {
            keys: Keys::NotLoaded,
            peers: Vec::new(),
            fragments: Reassembler::default(),
            outputs: Vec::new(),
            unsaved: false,
        }
    }

    /// Take what the host stored. Keys we cannot use are reported, and until the host answers that
    /// nothing private is sent, because we no longer know which chats are encrypted.
    ///
    /// A chat the user already asked to encrypt stays one that the store does not mention.
    pub(crate) fn load(&mut self, saved: SavedKeys) {
        let mut problem = None;
        self.keys = match saved.open_identity() {
            Ok(Some(identity)) => Keys::Ready(identity),
            // who we are is worth more than an empty store
            Ok(None) if matches!(self.keys, Keys::Ready(_)) => {
                self.unsaved = true;
                core::mem::replace(&mut self.keys, Keys::Fresh)
            }
            Ok(None) => Keys::Fresh,
            Err(found) => {
                problem = Some(found);
                Keys::Rejected
            }
        };
        let (before, unprotected): (Vec<Peer>, Vec<Peer>) = core::mem::take(&mut self.peers)
            .into_iter()
            .partition(|peer| peer.protected);
        self.withdraw(&unprotected);
        for entry in saved.peers {
            let mut peer = Peer::new(&entry.nick);
            match entry.pin() {
                Ok(pin) => peer.pin = pin,
                Err(found) => problem = problem.or(Some(found)),
            }
            peer.verified = entry.verified && peer.pin.is_some();
            peer.protected = entry.encrypted;
            peer.renamed_to = entry.renamed_to;
            self.peers.push(peer);
        }
        for known in before {
            // any looser mapping could take two people for one, and then we would forget the other
            let mut peer = self.take(&known.nick, Casemapping::Ascii);
            peer.reported = known.reported;
            if peer.pin.is_none() {
                (peer.pin, peer.verified) = (known.pin, known.verified);
            }
            self.protect(&mut peer);
            self.put(peer);
        }
        if let Some(problem) = problem {
            self.keys = Keys::Rejected;
            self.outputs.push(Output::KeysRejected(problem));
        }
    }

    /// Become somebody new, which every person we know will see as a changed key.
    pub(crate) fn reset_identity(&mut self, env: &mut Env<'_>) {
        let Some(random) = env.random.as_deref_mut() else {
            return;
        };
        self.keys = Keys::Ready(Identity::generate(random));
        for peer in &mut self.peers {
            peer.link = Link::default();
        }
        self.unsaved = true;
    }

    pub(crate) fn safety_number(&self) -> Option<String> {
        match &self.keys {
            Keys::Ready(identity) => Some(identity.fingerprint().safety_number()),
            _ => None,
        }
    }

    /// Everything that has to happen now. The host hears about a chat once, in its final state.
    pub(crate) fn drain(&mut self) -> Vec<Output> {
        self.forget_strangers();
        let mut outputs = core::mem::take(&mut self.outputs);
        let lost = self.fragments.take_lost().into_iter();
        outputs.extend(lost.map(|nick| Output::Lost { nick }));
        for peer in &mut self.peers {
            let now = (peer.state(), peer.key_in_question());
            if !matches!(now.0, EncryptionState::Stopped { .. }) {
                self.unsaved |= peer.renamed_to.take().is_some();
            }
            if now != peer.reported {
                outputs.push(Output::Changed {
                    nick: peer.nick.clone(),
                    state: now.0.clone(),
                    safety_number: now.1.map(super::keys::Fingerprint::safety_number),
                });
                peer.reported = now;
            }
        }
        outputs
    }

    /// What the host has to store, when that changed since the last time we said it.
    pub(crate) fn take_changed_keys(&mut self) -> Option<SavedKeys> {
        core::mem::take(&mut self.unsaved)
            .then(|| self.export())
            .flatten()
    }

    /// What the host has to store, or nothing while that would overwrite keys we never read.
    fn export(&self) -> Option<SavedKeys> {
        let identity = match &self.keys {
            Keys::NotLoaded | Keys::Rejected => return None,
            Keys::Fresh => None,
            Keys::Ready(identity) => Some(SavedIdentity::of(identity)),
        };
        Some(SavedKeys {
            version: SAVED_KEYS_VERSION,
            identity,
            peers: self
                .peers
                .iter()
                .filter(|peer| peer.is_saved())
                .map(Peer::to_saved)
                .collect(),
        })
    }

    /// Drop everyone we only ever heard from, once they want nothing or too many others do.
    fn forget_strangers(&mut self) {
        let is_waiting = |peer: &&Peer| !peer.is_saved() && !peer.link.is_idle();
        let waiting = self.peers.iter().filter(is_waiting).count();
        let mut excess = waiting.saturating_sub(MAX_STRANGERS);
        let forgotten: Vec<Peer> = self
            .peers
            .extract_if(.., |peer| {
                let is_excess = excess > 0 && is_waiting(&&*peer);
                excess -= usize::from(is_excess);
                is_excess || !peer.is_saved() && peer.link.is_idle()
            })
            .collect();
        self.withdraw(&forgotten);
    }

    /// Tell the host that there is nothing left to show about people we no longer remember.
    fn withdraw(&mut self, forgotten: &[Peer]) {
        let shown = forgotten
            .iter()
            .filter(|peer| peer.reported != (EncryptionState::None, None));
        self.outputs.extend(shown.map(|peer| Output::Changed {
            nick: peer.nick.clone(),
            state: EncryptionState::None,
            safety_number: None,
        }));
    }

    fn position(&self, nick: &str, casemapping: Casemapping) -> Option<usize> {
        let same = (0..)
            .zip(&self.peers)
            .filter(|(_, peer)| casemapping.eq(&peer.nick, nick));
        pick(same, nick).map(|(index, _)| index)
    }

    /// Take somebody out to work on them. [`Chats::put`] brings them back.
    fn take(&mut self, nick: &str, casemapping: Casemapping) -> Peer {
        match self.position(nick, casemapping) {
            Some(index) => self.peers.remove(index),
            None => Peer::new(nick),
        }
    }

    fn put(&mut self, peer: Peer) {
        self.peers.push(peer);
    }
}

// what the user and the clock do
impl Chats {
    pub(crate) fn act(&mut self, nick: &str, action: EncryptionAction, env: &mut Env<'_>) {
        let mut peer = self.take(nick, env.casemapping);
        peer.is_passing = false;
        let was_protected = peer.protected;
        match action {
            EncryptionAction::Start => self.start(&mut peer, env),
            EncryptionAction::Accept { safety_number } => {
                let is_shown = |offer: &Incoming| offer.key.is_shown_as(&safety_number);
                if peer.link.incoming.as_ref().is_some_and(is_shown) {
                    self.accept(&mut peer, env);
                }
            }
            EncryptionAction::Reject => self.reject(&mut peer, env),
            EncryptionAction::End => self.end(&mut peer, env),
            EncryptionAction::TrustNewKey { safety_number } => {
                self.trust_new_key(&mut peer, &safety_number, env);
            }
            EncryptionAction::MarkVerified { safety_number } => {
                let is_shown = |pin: super::keys::Fingerprint| pin.is_shown_as(&safety_number);
                if peer.link.review.is_none() && peer.pin.is_some_and(is_shown) {
                    self.unsaved |= !peer.verified;
                    peer.verified = true;
                }
            }
        }
        if peer.protected && !was_protected {
            peer.nick = nick.to_string();
        }
        self.put(peer);
    }

    fn start(&mut self, peer: &mut Peer, env: &mut Env<'_>) {
        if peer.link.review.is_some() {
            return;
        }
        if peer.link.incoming.is_some() {
            peer.reported = (EncryptionState::None, None);
            return;
        }
        self.protect(peer);
        if !peer.is_negotiating() && !peer.can_send() {
            self.offer(peer, env);
        }
    }

    fn accept(&mut self, peer: &mut Peer, env: &mut Env<'_>) {
        let Some(incoming) = peer.link.incoming.take() else {
            return;
        };
        self.protect(peer);
        self.answer_or_offer(peer, incoming, env);
    }

    /// The side that offered stops waiting after a while, so for an old offer we make our own.
    fn answer_or_offer(&mut self, peer: &mut Peer, incoming: Incoming, env: &mut Env<'_>) {
        if incoming.overdue {
            self.offer(peer, env);
        } else {
            self.answer(peer, incoming, env);
        }
    }

    fn reject(&mut self, peer: &mut Peer, env: &Env<'_>) {
        let reviewed = peer.link.review.take().and_then(|review| review.offer);
        // their client ends its session when it reads a refusal
        if peer.link.incoming.take().or(reviewed).is_some() && !peer.is_live() {
            self.send(peer, &Frame::Reject, env);
        }
    }

    fn end(&mut self, peer: &mut Peer, env: &Env<'_>) {
        if peer.link.session.is_some() || peer.is_negotiating() {
            self.send(peer, &Frame::Close, env);
        }
        peer.link = Link::default();
        self.unsaved |= peer.protected;
        peer.protected = false;
    }

    fn trust_new_key(&mut self, peer: &mut Peer, safety_number: &str, env: &mut Env<'_>) {
        let is_shown = |review: &mut Review| review.key.is_shown_as(safety_number);
        let Some(review) = peer.link.review.take_if(is_shown) else {
            return;
        };
        peer.pin = Some(review.key);
        peer.verified = false;
        peer.link = Link::default();
        self.unsaved = true;
        match review.offer {
            Some(incoming) if peer.protected => self.answer_or_offer(peer, incoming, env),
            None if peer.protected => self.offer(peer, env),
            // the user stopped encrypting this chat earlier, so the offer is still theirs to take
            offer => peer.link.incoming = offer,
        }
    }

    fn protect(&mut self, peer: &mut Peer) {
        self.unsaved |= !peer.protected;
        peer.protected = true;
    }

    pub(crate) fn expire(&mut self, env: &Env<'_>) {
        let mut peers = core::mem::take(&mut self.peers);
        for peer in &mut peers {
            peer.link.expire(env.now_ms);
            if let Some(bundle) = peer.link.repeat(env.now_ms) {
                self.send(peer, &Frame::Init(bundle), env);
            }
        }
        self.peers = peers;
        self.fragments.expire(env.now_ms);
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        self.peers
            .iter()
            .filter_map(|peer| peer.link.next_deadline())
            .chain(self.fragments.next_deadline())
            .min()
    }

    pub(crate) fn disconnected(&mut self) {
        for peer in &mut self.peers {
            peer.link.disconnect();
        }
    }

    /// Offer again to the people we lost a session with.
    pub(crate) fn connected(&mut self, env: &mut Env<'_>) {
        let waiting: Vec<String> = self
            .peers
            .iter()
            .filter(|peer| peer.link.resume && peer.protected)
            .map(|peer| peer.nick.clone())
            .take(RESUME_BURST)
            .collect();
        for peer in &mut self.peers {
            peer.link.resume = false;
        }
        for nick in waiting {
            let mut peer = self.take(&nick, env.casemapping);
            if peer.link.review.is_none() {
                self.offer(&mut peer, env);
            }
            self.put(peer);
        }
    }

    /// Offer again under our own new nick to everyone we have a session with. They know us by the
    /// old one unless we share a channel, and a session goes by the name.
    pub(crate) fn renamed_ourselves(&mut self, env: &mut Env<'_>) {
        for peer in &mut self.peers {
            if peer.link.session.is_some() {
                peer.link.disconnect();
            }
        }
        self.connected(env);
    }

    /// Note who we do not see now, because somebody else can take their nick without our knowing.
    pub(crate) fn lose_sight(&mut self, is_unseen: impl Fn(&str) -> bool) {
        let known = self.peers.iter_mut().filter(|peer| !peer.link.is_idle());
        for peer in known.filter(|peer| is_unseen(&peer.nick)) {
            peer.link.may_be_another = true;
        }
    }

    /// Follow somebody to their new nick.
    ///
    /// The old nick keeps its key and stays encrypted, because whoever takes it next must not get
    /// the plain text that was meant for its last owner. The new one gets both as well, and the
    /// session only while we know that it is the same person. `is_taken` says that there is a
    /// conversation with the new nick already.
    pub(crate) fn renamed(&mut self, from: &str, to: &str, is_taken: bool, env: &mut Env<'_>) {
        // the next connection may tell the two spellings apart, so we keep the one the user chose
        if env.casemapping.eq(from, to) {
            return;
        }
        let Some(index) = self.position(from, env.casemapping) else {
            self.lose_sight(|nick| env.casemapping.eq(nick, to));
            return;
        };
        let crowded = self.peers.len() >= MAX_PEERS;
        let Some(old) = self.peers.get_mut(index) else {
            return;
        };
        let mut link = Link::default();
        link.problem = Some(EncryptionProblem::SessionLost);
        if !old.link.may_be_another {
            old.renamed_to = (old.is_live() && !old.is_shared).then(|| to.to_string());
            core::mem::swap(&mut old.link, &mut link);
        }
        let (pin, verified, protected) = (old.pin, old.verified, old.protected);
        if crowded && !protected {
            self.peers.remove(index);
        }

        let mut new = self.take(to, env.casemapping);
        let is_theirs = new.pin.is_some() && new.pin == pin;
        new.is_shared |= (is_taken || new.is_saved()) && !is_theirs;
        new.is_passing |= !new.is_saved();
        new.renamed_to = None;
        self.unsaved |= pin.is_some() || protected;
        // somebody we hold no key of yet may have offered one, and it says who they are as well
        let key = pin.or(link.incoming.as_ref().map(|incoming| incoming.key));
        match key {
            Some(key) if new.distrusts(key) => new.put_under_review(key, link.incoming),
            _ => {
                new.verified = verified || (new.verified && new.pin.is_some());
                new.pin = new.pin.or(pin);
                new.link = link;
            }
        }
        new.protected |= protected;
        // an offer under a name the user encrypts already leaves nothing to decide
        if let Some(incoming) = new.link.incoming.take_if(|_| new.protected) {
            self.answer_or_offer(&mut new, incoming, env);
        }
        self.forget_passed(pin);
        self.put(new);
    }

    /// Forget the oldest names that the person with this key only passed through, and tell the host.
    fn forget_passed(&mut self, pin: Option<Fingerprint>) {
        let is_passed = |peer: &Peer| peer.is_passing && peer.pin == pin;
        let passed = self.peers.iter().filter(|peer| is_passed(peer)).count();
        let excess = passed.saturating_sub(MAX_PASSED_NAMES);
        let forgotten = self.peers.extract_if(.., |peer| is_passed(peer));
        let forgotten: Vec<Peer> = forgotten.take(excess).collect();
        self.unsaved |= !forgotten.is_empty();
        self.withdraw(&forgotten);
    }
}

// what the other side sends
impl Chats {
    /// Read a frame somebody sent us.
    ///
    /// A message replayed from history opens where a live one would, and nothing else in history
    /// moves the chat.
    pub(crate) fn receive(
        &mut self,
        nick: &str,
        value: &str,
        carrier: Carrier,
        historical: bool,
        env: &mut Env<'_>,
    ) -> Opened {
        let unreadable = match carrier {
            Carrier::Control => Opened::Nothing,
            Carrier::Message => Opened::Unreadable,
        };
        let sender = Sender {
            nick: nick.to_string(),
            silent: historical || carrier == Carrier::Control,
        };
        let frame = match self.whole(&sender, value, env.now_ms, env.casemapping) {
            Value::Fragment(_) => return Opened::Nothing,
            Value::Malformed => return unreadable,
            Value::OtherVersion => {
                if !historical {
                    self.other_version(nick, env);
                }
                return unreadable;
            }
            Value::Frame(frame) => frame,
        };
        if frame.is_message() != (carrier == Carrier::Message) {
            return unreadable;
        }
        let mut peer = self.take(nick, env.casemapping);
        let opened = match frame {
            Frame::Text(message) => read(&mut peer, &message, historical, env)
                .map(|text| Opened::Text(String::from_utf8_lossy(&text).into_owned())),
            Frame::File(message) => {
                read(&mut peer, &message, historical, env).map(|text| file_in(&text))
            }
            _ if historical => Some(Opened::Nothing),
            control => {
                self.negotiate(&mut peer, control, env);
                Some(Opened::Nothing)
            }
        };
        if opened.is_none() && !historical {
            self.recover(&mut peer, env);
        }
        self.put(peer);
        opened.unwrap_or(Opened::Unreadable)
    }

    /// What a frame of our own says when we did not send it from here, such as from another device.
    pub(crate) fn receive_own(
        &mut self,
        nick: &str,
        value: &str,
        now_ms: u64,
        casemapping: Casemapping,
    ) -> Opened {
        // our fragments must not take the places kept for theirs
        let sender = Sender {
            nick: alloc::format!(">{nick}"),
            silent: true,
        };
        match self.whole(&sender, value, now_ms, casemapping) {
            Value::Frame(frame) if frame.is_message() => Opened::Unreadable,
            _ => Opened::Nothing,
        }
    }

    /// The value itself, or the one its fragment completes. A fragment holds no other fragment.
    fn whole(
        &mut self,
        sender: &Sender,
        value: &str,
        now_ms: u64,
        casemapping: Casemapping,
    ) -> Value {
        let fragment = match Value::parse(value) {
            Value::Fragment(fragment) => fragment,
            whole => return whole,
        };
        let peers = &self.peers;
        let is_known = |nick: &str| {
            peers
                .iter()
                .any(|peer| peer.is_withheld() && casemapping.eq(&peer.nick, nick))
        };
        match self
            .fragments
            .add(sender, fragment.clone(), now_ms, is_known)
        {
            None => Value::Fragment(fragment),
            Some(whole) => match Value::parse(&whole) {
                Value::Fragment(_) => Value::Malformed,
                whole => whole,
            },
        }
    }

    fn negotiate(&mut self, peer: &mut Peer, frame: Frame, env: &mut Env<'_>) {
        match frame {
            Frame::Init(bundle) => self.offered(peer, bundle, env),
            Frame::Accept(response) => self.answered(peer, &response, env),
            Frame::Reject => rejected(peer),
            Frame::Close => closed(peer),
            Frame::Ack(message) | Frame::Text(message) | Frame::File(message) => {
                read(peer, &message, false, env);
            }
        }
    }

    fn is_own(&self, key: super::keys::Fingerprint) -> bool {
        matches!(&self.keys, Keys::Ready(identity) if identity.fingerprint() == key)
    }

    fn offered(&mut self, peer: &mut Peer, bundle: Bundle, env: &mut Env<'_>) {
        let Ok(key) = bundle.verify() else {
            return;
        };
        // somebody who sends our own offer back to us holds none of our keys
        if self.is_own(key) || peer.link.review.is_some() && !peer.distrusts(key) {
            return;
        }
        let incoming = Incoming {
            bundle,
            key,
            received_ms: env.now_ms,
            overdue: false,
        };
        if peer.distrusts(key) {
            peer.put_under_review(key, Some(incoming));
            return;
        }
        if peer.link.is_offering() && self.keeps_own_offer(key) {
            peer.link.cross(env.now_ms);
            return;
        }
        let is_repeat = |held: &Unconfirmed| held.bundle == incoming.bundle;
        if peer.link.unconfirmed.as_ref().is_some_and(is_repeat) {
            return;
        }
        if !peer.protected {
            peer.link.incoming = Some(incoming);
            peer.link.may_be_another = false;
        } else if peer.link.may_answer(env.now_ms) {
            peer.link.outgoing = None;
            self.answer(peer, incoming, env);
        }
    }

    /// When both sides offer, the lower key keeps its offer until that runs out, on every client.
    fn keeps_own_offer(&self, theirs: super::keys::Fingerprint) -> bool {
        matches!(&self.keys, Keys::Ready(identity) if identity.fingerprint() < theirs)
    }

    fn answered(&mut self, peer: &mut Peer, response: &Response, env: &mut Env<'_>) {
        let (Some(outgoing), Keys::Ready(identity), Some(random)) =
            (&peer.link.outgoing, &self.keys, env.random.as_deref_mut())
        else {
            return;
        };
        let Ok(key) = response.verify() else {
            return;
        };
        if identity.fingerprint() == key {
            return;
        }
        let Ok(mut ratchet) = outgoing.offer.complete(identity, response, random) else {
            return;
        };
        if peer.distrusts(key) {
            peer.put_under_review(key, None);
            return;
        }
        let Ok(proof) = ratchet.encrypt(&[]) else {
            return;
        };
        self.unsaved |= peer.pin.is_none();
        peer.pin_first(key);
        peer.link.confirm(ratchet, env.now_ms);
        self.send(peer, &Frame::Ack(proof), env);
    }

    fn other_version(&mut self, nick: &str, env: &Env<'_>) {
        let mut peer = self.take(nick, env.casemapping);
        if !peer.link.answered.with_reject && !peer.is_live() {
            peer.link.answered.with_reject = true;
            self.send(&peer, &Frame::Reject, env);
        }
        if peer.link.outgoing.take().is_some() {
            peer.link.problem = Some(EncryptionProblem::UnsupportedVersion);
        }
        self.put(peer);
    }

    /// Something arrived that no session of ours opens, so the two sides are out of step.
    ///
    /// Where the user already agreed to encrypt we offer once more. Anybody else is told that we
    /// hold no session, so their side stops writing into one.
    fn recover(&mut self, peer: &mut Peer, env: &mut Env<'_>) {
        if peer.link.review.is_some() || peer.link.incoming.is_some() || peer.is_negotiating() {
            return;
        }
        if peer.protected {
            if !peer.link.answered.with_offer {
                peer.link.answered.with_offer = true;
                self.offer(peer, env);
            }
        } else if !peer.link.answered.with_close {
            peer.link.answered.with_close = true;
            self.send(peer, &Frame::Close, env);
        }
    }
}

// what we send
impl Chats {
    /// Encrypt something for one person, into the tag values to send. It never says that plain text
    /// may go, which is for [`Chats::is_withheld`] alone.
    pub(crate) fn seal(
        &mut self,
        nick: &str,
        body: Body<'_>,
        env: &mut Env<'_>,
    ) -> Result<Vec<String>, WithheldReason> {
        if self.has_no_keys() {
            return Err(WithheldReason::KeysUnavailable);
        }
        let mut peer = self.take(nick, env.casemapping);
        peer.is_passing = false;
        let sealed = self.seal_for(&mut peer, body, env);
        self.put(peer);
        sealed
    }

    fn seal_for(
        &mut self,
        peer: &mut Peer,
        body: Body<'_>,
        env: &mut Env<'_>,
    ) -> Result<Vec<String>, WithheldReason> {
        if peer.link.review.is_some() {
            return Err(WithheldReason::KeyChanged);
        }
        let (text, room) = match body {
            Body::Text(text) => (text.to_string(), MAX_TEXT_BYTES),
            Body::File(file, caption) => (file::descriptor(file, caption), MAX_FILE_TEXT_BYTES),
            Body::Other => return Err(WithheldReason::NotEncryptable),
        };
        if text.len() > room {
            return Err(WithheldReason::TooLong);
        }
        if !peer.can_send() || env.blocked.is_some() {
            if peer.protected && !peer.is_negotiating() {
                self.offer(peer, env);
            }
            return Err(WithheldReason::NotReady);
        }
        let message = peer
            .link
            .session
            .as_mut()
            .and_then(|session| session.encrypt(text.as_bytes()).ok())
            .ok_or(WithheldReason::NotReady)?;
        let frame = match body {
            Body::File(..) => Frame::File(message),
            _ => Frame::Text(message),
        };
        Ok(values_of(&frame, env))
    }

    /// Whether we know that this names a person whose chat is encrypted. A nick can start with a
    /// `^`, so the server has no say in this.
    pub(crate) fn is_guarded(&self, nick: &str, casemapping: Casemapping) -> bool {
        self.position(nick, casemapping)
            .and_then(|index| self.peers.get(index))
            .is_some_and(Peer::is_withheld)
    }

    /// Whether plain text to this person has to be encrypted or refused, which it also is while we
    /// do not know which chats are encrypted.
    pub(crate) fn is_withheld(&self, nick: &str, casemapping: Casemapping) -> bool {
        self.has_no_keys() || self.is_guarded(nick, casemapping)
    }

    /// Whether we know that plain text to this person goes out as it is.
    pub(crate) fn is_plain(&self, nick: &str, casemapping: Casemapping) -> bool {
        matches!(self.keys, Keys::Fresh | Keys::Ready(_)) && !self.is_guarded(nick, casemapping)
    }

    /// True while the stored keys are ones we cannot use.
    pub(crate) fn has_no_keys(&self) -> bool {
        matches!(self.keys, Keys::Rejected)
    }

    /// How encrypted the chat with a person is, the number of the key that is about, and the nick they
    /// have now.
    pub(crate) fn states(
        &self,
        casemapping: Casemapping,
    ) -> impl Fn(&str) -> (EncryptionState, Option<String>, Option<String>) {
        let mut by_name = BTreeMap::<_, Vec<_>>::new();
        for (index, peer) in (0..).zip(&self.peers) {
            let same = by_name.entry(casemapping.fold(&peer.nick)).or_default();
            same.push((index, peer));
        }
        move |nick| {
            let same = by_name.get(&casemapping.fold(nick));
            pick(same.into_iter().flatten().copied(), nick)
                .map(|(_, peer)| {
                    let number = peer.key_in_question().map(Fingerprint::safety_number);
                    (peer.state(), number, peer.renamed_to.clone())
                })
                .unwrap_or_default()
        }
    }

    /// Every name with an encryption state to show, also one that somebody had before.
    pub(crate) fn shown(&self) -> impl Iterator<Item = &str> {
        self.peers
            .iter()
            .filter(|peer| peer.state() != EncryptionState::None)
            .map(|peer| peer.nick.as_str())
    }

    /// Make sure we have what a session needs, and an identity.
    fn ready(&mut self, env: &mut Env<'_>) -> Result<(), EncryptionProblem> {
        if let Some(problem) = env.blocked {
            return Err(problem);
        }
        let random = env
            .random
            .as_deref_mut()
            .ok_or(EncryptionProblem::NotSeeded)?;
        match self.keys {
            Keys::NotLoaded | Keys::Rejected => Err(EncryptionProblem::KeysUnavailable),
            Keys::Ready(_) => Ok(()),
            Keys::Fresh => {
                self.keys = Keys::Ready(Identity::generate(random));
                self.unsaved = true;
                Ok(())
            }
        }
    }

    fn offer(&mut self, peer: &mut Peer, env: &mut Env<'_>) {
        if let Err(problem) = self.ready(env) {
            peer.link.problem = Some(problem);
            peer.link.resume = problem == EncryptionProblem::SessionLost;
            return;
        }
        let (Keys::Ready(identity), Some(random)) = (&self.keys, env.random.as_deref_mut()) else {
            return;
        };
        let (offer, bundle) = Offer::create(identity, random);
        peer.link.outgoing = Some(Outgoing {
            offer,
            bundle: bundle.clone(),
            sent_ms: env.now_ms,
            overdue: false,
            repeat_at_ms: None,
        });
        self.send(peer, &Frame::Init(bundle), env);
    }

    fn answer(&mut self, peer: &mut Peer, incoming: Incoming, env: &mut Env<'_>) {
        if peer.distrusts(incoming.key) {
            peer.put_under_review(incoming.key, Some(incoming));
            return;
        }
        if let Err(problem) = self.ready(env) {
            peer.link.problem = Some(problem);
            return;
        }
        let (Keys::Ready(identity), Some(random)) = (&self.keys, env.random.as_deref_mut()) else {
            return;
        };
        let Ok((response, ratchet)) = handshake::answer(identity, &incoming.bundle, random) else {
            return;
        };
        self.unsaved |= peer.pin.is_none();
        peer.pin_first(incoming.key);
        peer.link.unconfirmed = Some(Unconfirmed {
            ratchet,
            bundle: incoming.bundle,
            answered_ms: env.now_ms,
        });
        self.send(peer, &Frame::Accept(response), env);
    }

    fn send(&mut self, peer: &Peer, frame: &Frame, env: &Env<'_>) {
        if env.blocked.is_none() {
            self.outputs.push(Output::Send {
                nick: peer.nick.clone(),
                values: alloc::vec![frame.to_value()],
            });
        }
    }
}

/// The tag values that carry a frame, cut into fragments when it takes more than one.
fn values_of(frame: &Frame, env: &mut Env<'_>) -> Vec<String> {
    let id: [u8; 16] = env
        .random
        .as_deref_mut()
        .map(Random::bytes)
        .unwrap_or_default();
    wire::split(frame.to_value(), &super::base64_encode(id))
}

/// Open a message with the session it belongs to. One that opens in a session we answered proves
/// that session, which then replaces the one before it.
fn read(
    peer: &mut Peer,
    message: &RatchetMessage,
    historical: bool,
    env: &mut Env<'_>,
) -> Option<Vec<u8>> {
    let random = env.random.as_deref_mut()?;
    let link = &mut peer.link;
    if let Some(mut unconfirmed) = link.unconfirmed.take() {
        if let Ok(text) = unconfirmed.ratchet.decrypt(message, random) {
            link.confirm(unconfirmed.ratchet, env.now_ms);
            return Some(text);
        }
        link.unconfirmed = Some(unconfirmed);
    }
    if let Some(session) = &mut link.session
        && let Ok(text) = session.decrypt(message, random)
    {
        // a replayed message can be older than what they said since
        link.peer_closed &= historical;
        link.may_be_another &= historical;
        link.answered.with_offer &= historical;
        return Some(text);
    }
    let (replaced, _) = link.replaced.as_mut()?;
    replaced.decrypt(message, random).ok()
}

fn file_in(text: &[u8]) -> Opened {
    core::str::from_utf8(text)
        .ok()
        .and_then(file::parse_descriptor)
        .map_or(Opened::Unreadable, |(file, caption)| {
            Opened::File(file, caption)
        })
}

/// Nobody signs a refusal, so it ends an offer of ours and never a session.
fn rejected(peer: &mut Peer) {
    if peer.link.outgoing.take().is_some() {
        peer.link.problem = Some(EncryptionProblem::Rejected);
        peer.link.peer_closed = true;
    }
}

/// Nobody signs a close either, so we note the claim, and only an offer of theirs goes with it.
fn closed(peer: &mut Peer) {
    peer.link.incoming = None;
    peer.link.peer_closed = peer.link.session.is_some();
}
