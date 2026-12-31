//! One person as the encryption sees them: the key we know, and how far a session has got.

use alloc::string::String;

use super::handshake::{Bundle, Offer};
use super::keys::Fingerprint;
use super::ratchet::Ratchet;
use super::saved::SavedPeer;

/// How long the other side has to answer before we report that it did not.
const ANSWER_TIMEOUT_MS: u64 = 20_000;

/// How long the answer to an offer of ours may take when theirs crossed with it. The web client takes
/// the same offer twice for two, so we send it again only once we can tell that it got lost.
const CROSSING_MS: u64 = 3_000;

/// A person may take a while to press accept, so an answer to an older offer still counts.
const OFFER_LIFETIME_MS: u64 = 600_000;

/// How long a session we replaced still reads what crossed with its replacement.
const REPLACED_LIFETIME_MS: u64 = 60_000;

/// How many offers we answer on our own in one [`ANSWER_TIMEOUT_MS`].
const MAX_AUTOMATIC_ANSWERS: u32 = 5;

/// What the user decided about encrypting a chat.
///
/// A decision about a key carries the safety number the user was looking at. When another key took
/// its place in the meantime the decision does nothing, and the host already has the event that
/// shows the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum EncryptionAction {
    /// Offer to encrypt, or offer again after a session stopped. While an offer of theirs waits
    /// this shows it again, because only [`EncryptionAction::Accept`] names the key it takes.
    Start,
    /// Take up the offer they made.
    Accept {
        /// The number shown with the offer.
        safety_number: String,
    },
    /// Turn down the offer they made, or keep the key we already trust.
    Reject,
    /// Stop encrypting. This is the only way back to plain text.
    End,
    /// Trust the key they changed to.
    TrustNewKey {
        /// The number shown for the new key.
        safety_number: String,
    },
    /// Record that the user compared the safety number with them.
    MarkVerified {
        /// The number they compared.
        safety_number: String,
    },
}

/// How far a chat has got towards being encrypted.
///
/// Plain text leaves in [`EncryptionState::None`] and [`EncryptionState::OfferReceived`] only.
///
/// Encryption covers texts, captions and files. The server still sees who writes to whom and when,
/// how long a message is, what we reply to or redact, how far we have read, and every reaction. In
/// a chat the user encrypts we tell it neither that the user is typing nor why they redact.
///
/// What it cannot promise, for a host to word its own promises by:
/// - A nick proves nothing. The safety number says whose key it is, and until the two people
///   compared it the first key we saw may be anybody's, the server's included.
/// - A server can swallow a message. Without `echo-message` nobody finds out.
/// - Text the user sends to a services bot, such as `PRIVMSG MemoServ :SEND bob hi`, goes to the
///   bot, and the engine cannot tell that it is meant for somebody else. It catches `MEMO SEND`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(tag = "type", rename_all = "snake_case"))]
pub enum EncryptionState {
    /// The chat is not encrypted and the user has not asked for it.
    #[default]
    None,
    /// One side offered and the other has not finished answering. Nothing can be sent yet.
    Negotiating,
    /// They offered to encrypt, and the user has not decided.
    OfferReceived,
    /// Messages are encrypted.
    Established {
        /// True when the user compared the safety number with them.
        verified: bool,
        /// True when they said they closed the session and nothing has proved otherwise since.
        ///
        /// Nobody signs that claim, so the session still reads. We send nothing into it, and the
        /// next message offers a new one.
        peer_closed: bool,
    },
    /// They use another key than the one we know. Nothing is sent until the user reviews it.
    KeyChanged {
        /// The number of the key we know. The event carries the number of the new one.
        previous_safety_number: Option<String>,
    },
    /// The user wants this chat encrypted and it is not. Nothing is sent until it is, or until the
    /// user ends encryption.
    Stopped {
        /// Why there is no session.
        reason: EncryptionProblem,
    },
}

/// Why a chat the user wants encrypted has no session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export, export_to = "obby.ts"))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum EncryptionProblem {
    /// The session went with the connection or the last run. The next message offers a new one.
    SessionLost,
    /// They did not answer in time.
    NoResponse,
    /// They turned the offer down.
    Rejected,
    /// Their client speaks another version of the protocol.
    UnsupportedVersion,
    /// The server does not carry client tags.
    UnsupportedServer,
    /// The host has not called `Client::seed_random`.
    NotSeeded,
    /// The host has not loaded the saved keys, or they could not be read.
    KeysUnavailable,
}

/// An offer of ours that waits for its answer.
pub(super) struct Outgoing {
    pub(super) offer: Offer,
    pub(super) bundle: Bundle,
    pub(super) sent_ms: u64,
    /// We reported that no answer came. One that comes later still counts.
    pub(super) overdue: bool,
    /// They offered before they had ours, which goes out again at this time.
    pub(super) repeat_at_ms: Option<u64>,
}

/// An offer of theirs that waits for a decision.
#[derive(Clone)]
pub(super) struct Incoming {
    pub(super) bundle: Bundle,
    pub(super) key: Fingerprint,
    pub(super) received_ms: u64,
    /// Their side has stopped waiting for the answer.
    pub(super) overdue: bool,
}

/// A session we answered that has not proved itself.
///
/// Anyone on the path can replay an old offer, so the session we already have goes on until a
/// message opens in this one.
pub(super) struct Unconfirmed {
    pub(super) ratchet: Ratchet,
    pub(super) bundle: Bundle,
    pub(super) answered_ms: u64,
}

/// A key that differs from the one we know.
pub(super) struct Review {
    pub(super) key: Fingerprint,
    pub(super) offer: Option<Incoming>,
}

pub(super) struct Peer {
    pub(super) nick: String,
    pub(super) pin: Option<Fingerprint>,
    pub(super) verified: bool,
    /// The user wants this chat encrypted, so plain text to it is refused.
    pub(super) protected: bool,
    /// They came by this nick by themselves, and the user never wrote to it.
    pub(super) is_passing: bool,
    /// Somebody else was known by this nick before they took it.
    pub(super) is_shared: bool,
    /// The nick they changed this one for.
    pub(super) renamed_to: Option<String>,
    pub(super) link: Link,
    /// What the host was last told.
    pub(super) reported: (EncryptionState, Option<Fingerprint>),
}

/// What we already did about frames we cannot read, so that a stream of them gets one reaction.
#[derive(Default, PartialEq, Eq)]
pub(super) struct Answered {
    /// We offered again, and no message has opened since.
    pub(super) with_offer: bool,
    /// We said that we hold no session.
    pub(super) with_close: bool,
    /// We said that we do not speak their version.
    pub(super) with_reject: bool,
}

/// Everything about a peer that ends with the connection or the process.
#[derive(Default)]
pub(super) struct Link {
    pub(super) session: Option<Ratchet>,
    /// The connection dropped, so the session reads what was in flight and sends nothing.
    pub(super) stale: bool,
    /// The session before this one, and when it was replaced. It only reads.
    pub(super) replaced: Option<(Ratchet, u64)>,
    pub(super) outgoing: Option<Outgoing>,
    pub(super) incoming: Option<Incoming>,
    pub(super) unconfirmed: Option<Unconfirmed>,
    pub(super) review: Option<Review>,
    pub(super) problem: Option<EncryptionProblem>,
    pub(super) peer_closed: bool,
    /// The nick was out of our sight, so the one who has it now can be somebody else.
    pub(super) may_be_another: bool,
    /// Offer again as soon as we are connected.
    pub(super) resume: bool,
    pub(super) answered: Answered,
    answers_since_ms: u64,
    answers: u32,
}

impl Peer {
    pub(super) fn new(nick: &str) -> Self {
        Self {
            nick: nick.into(),
            pin: None,
            verified: false,
            protected: false,
            is_passing: false,
            is_shared: false,
            renamed_to: None,
            link: Link::default(),
            reported: (EncryptionState::None, None),
        }
    }

    pub(super) fn to_saved(&self) -> SavedPeer {
        SavedPeer {
            verified: self.verified,
            encrypted: self.protected,
            renamed_to: self.renamed_to.clone(),
            ..SavedPeer::new(&self.nick, self.pin)
        }
    }

    pub(super) fn is_saved(&self) -> bool {
        self.pin.is_some() || self.protected
    }

    /// True while there is a session with the key we know.
    pub(super) fn is_live(&self) -> bool {
        self.link.session.is_some() && !self.link.stale && self.link.review.is_none()
    }

    /// True when they can read what we encrypt now. While a session we answered waits for its proof
    /// they may have given up the one before it.
    pub(super) fn can_send(&self) -> bool {
        self.is_live() && !self.link.peer_closed && self.link.unconfirmed.is_none()
    }

    /// True when plain text to this person has to be refused.
    pub(super) fn is_withheld(&self) -> bool {
        self.protected || self.link.review.is_some()
    }

    pub(super) fn is_negotiating(&self) -> bool {
        self.link.unconfirmed.is_some() || self.link.is_offering()
    }

    pub(super) fn state(&self) -> EncryptionState {
        if self.link.review.is_some() {
            EncryptionState::KeyChanged {
                previous_safety_number: self.pin.map(Fingerprint::safety_number),
            }
        } else if self.is_negotiating() && !self.can_send() {
            EncryptionState::Negotiating
        } else if self.is_live() {
            EncryptionState::Established {
                verified: self.verified,
                peer_closed: self.link.peer_closed,
            }
        } else if self.link.incoming.is_some() {
            EncryptionState::OfferReceived
        } else if self.protected {
            EncryptionState::Stopped {
                reason: self.link.problem.unwrap_or(EncryptionProblem::SessionLost),
            }
        } else {
            EncryptionState::None
        }
    }

    /// The key the state is about.
    pub(super) fn key_in_question(&self) -> Option<Fingerprint> {
        let review = self.link.review.as_ref().map(|review| review.key);
        let offered = self.link.incoming.as_ref().map(|incoming| incoming.key);
        review.or(offered).or(self.pin)
    }

    /// Pin the first key we see. The pin moves only when the user trusts another one.
    pub(super) fn pin_first(&mut self, key: Fingerprint) {
        self.pin.get_or_insert(key);
    }

    pub(super) fn distrusts(&self, key: Fingerprint) -> bool {
        self.pin.is_some_and(|pin| pin != key)
    }

    /// Stop the chat until the user decides about a key that is not the one we know.
    pub(super) fn put_under_review(&mut self, key: Fingerprint, offer: Option<Incoming>) {
        self.link.outgoing = None;
        self.link.unconfirmed = None;
        self.link.incoming = None;
        self.link.review = Some(Review { key, offer });
    }
}

impl Link {
    /// Put a session that proved itself in the place of the one before it.
    pub(super) fn confirm(&mut self, ratchet: Ratchet, now_ms: u64) {
        let (answers_since_ms, answers) = (self.answers_since_ms, self.answers);
        *self = Self {
            session: Some(ratchet),
            replaced: self.session.take().map(|session| (session, now_ms)),
            answers_since_ms,
            answers,
            ..Self::default()
        };
    }

    /// True while an offer of ours waits for its answer.
    pub(super) fn is_offering(&self) -> bool {
        self.outgoing
            .as_ref()
            .is_some_and(|outgoing| !outgoing.overdue)
    }

    /// Everyone can ask us to do public key work by offering, so we answer a few and then wait.
    pub(super) fn may_answer(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.answers_since_ms) > ANSWER_TIMEOUT_MS {
            self.answers_since_ms = now_ms;
            self.answers = 0;
        }
        self.answers += 1;
        self.answers <= MAX_AUTOMATIC_ANSWERS
    }

    /// They offered while ours is on its way, or lost. They are here now and wait for ours, so the time
    /// they have to answer it starts again.
    pub(super) fn cross(&mut self, now_ms: u64) {
        if let Some(outgoing) = &mut self.outgoing {
            outgoing.sent_ms = now_ms;
            let at_ms = now_ms.saturating_add(CROSSING_MS);
            outgoing.repeat_at_ms.get_or_insert(at_ms);
        }
    }

    /// The offer that has to go out again now.
    pub(super) fn repeat(&mut self, now_ms: u64) -> Option<Bundle> {
        let outgoing = self.outgoing.as_mut().filter(|it| !it.overdue)?;
        outgoing.repeat_at_ms.take_if(|at_ms| *at_ms <= now_ms)?;
        Some(outgoing.bundle.clone())
    }

    /// Give up on whatever ran out of time.
    pub(super) fn expire(&mut self, now_ms: u64) {
        let is_over = |since_ms: u64, wait_ms| now_ms.saturating_sub(since_ms) >= wait_ms;
        let is_late = |since_ms| is_over(since_ms, ANSWER_TIMEOUT_MS);
        if let Some(outgoing) = &mut self.outgoing
            && is_late(outgoing.sent_ms)
            && !outgoing.overdue
        {
            outgoing.overdue = true;
            self.answered.with_offer = false;
            self.problem = Some(EncryptionProblem::NoResponse);
        }
        let unanswered = |held: &mut Unconfirmed| is_late(held.answered_ms);
        if self.unconfirmed.take_if(unanswered).is_some() {
            self.problem = Some(EncryptionProblem::NoResponse);
        }
        let reviewed = self
            .review
            .as_mut()
            .and_then(|review| review.offer.as_mut());
        for offer in self.incoming.iter_mut().chain(reviewed) {
            offer.overdue = is_late(offer.received_ms);
        }
        self.replaced
            .take_if(|(_, since_ms)| is_over(*since_ms, REPLACED_LIFETIME_MS));
        self.outgoing
            .take_if(|outgoing| is_over(outgoing.sent_ms, OFFER_LIFETIME_MS));
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        let waiting = self.outgoing.as_ref().filter(|it| !it.overdue);
        let offered = waiting.map(|outgoing| outgoing.sent_ms);
        let answered = self.unconfirmed.as_ref().map(|held| held.answered_ms);
        let reviewed = self
            .review
            .as_ref()
            .and_then(|review| review.offer.as_ref());
        let received = self
            .incoming
            .iter()
            .chain(reviewed)
            .filter(|offer| !offer.overdue)
            .map(|offer| offer.received_ms);
        offered
            .into_iter()
            .chain(answered)
            .chain(received)
            .map(|since_ms| since_ms.saturating_add(ANSWER_TIMEOUT_MS))
            .chain(waiting.and_then(|outgoing| outgoing.repeat_at_ms))
            .min()
    }

    /// The connection is gone. What was in flight may still arrive, so the session keeps reading.
    pub(super) fn disconnect(&mut self) {
        if self.session.is_some() || self.outgoing.is_some() || self.unconfirmed.is_some() {
            self.stale = self.session.is_some();
            self.resume = true;
            self.problem = Some(EncryptionProblem::SessionLost);
        }
        self.outgoing = None;
        self.unconfirmed = None;
    }

    pub(super) fn is_idle(&self) -> bool {
        self.session.is_none()
            && self.outgoing.is_none()
            && self.incoming.is_none()
            && self.unconfirmed.is_none()
            && self.review.is_none()
            && self.answered == Answered::default()
    }
}
