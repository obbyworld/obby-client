//! `BATCH` framing: nesting, interleaving, and per-batch message buffering.
//!
//! This module only ever sees `BATCH` lines and the messages that carry a `batch` tag; it holds
//! no reference to anything else the client knows, so a batch can be assembled and torn down the
//! same way whether it wraps `chathistory`, a netsplit, or a type this crate has never heard of.

use alloc::borrow::ToOwned;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

use obby_proto::{MessageTag, MessageTags, RawMessage};

/// How many messages a single batch buffers.
///
/// A server that opens a batch and never closes it, whether by bug or by malice, would otherwise
/// let this connection's memory grow without bound; this is the ceiling on any one batch's damage.
const MAX_BUFFERED: usize = 1024;

/// How many batches may be open at once.
///
/// The per-batch bound says nothing about how many batches there are, so a server that opens
/// references and never closes them would otherwise grow this map without bound.
const MAX_OPEN: usize = 64;

/// How many bytes a single batch buffers.
const MAX_BUFFERED_BYTES: usize = 1024 * 1024;

/// The batch that wraps the reply to a command we labelled.
const LABELED_RESPONSE: &str = "labeled-response";

/// The batches that say why many people leave or come back at once.
pub(crate) const NETSPLIT: &str = "netsplit";
pub(crate) const NETJOIN: &str = "netjoin";

/// The tag we put on a line that came in one of these, holding the type of the batch.
pub(crate) const NETWORK_BATCH_TAG: &str = "network-batch";

/// The batches that replay what happened before.
const HISTORY_KINDS: [&str; 2] = ["chathistory", "znc.in/playback"];

/// True for a batch type whose lines happened before now.
pub(crate) fn is_history(kind: &str) -> bool {
    HISTORY_KINDS
        .iter()
        .any(|known| kind.eq_ignore_ascii_case(known))
}

/// Roughly how much memory a message holds.
fn weight(message: &RawMessage) -> usize {
    let params: usize = message.params.iter().map(String::len).sum();
    let tags: usize = message
        .tags
        .iter()
        .map(|tag| tag.key.len() + tag.value.as_ref().map_or(0, String::len))
        .sum();
    params + tags
}

/// One batch that finished, with everything it collected while it was open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ClosedBatch {
    /// The batch type from its `BATCH +ref type` line, kept even when we don't recognise it.
    pub(crate) kind: String,
    /// The parameters that followed the type on the open line.
    pub(crate) params: Vec<String>,
    /// The tags on the open line, which describe the whole batch: one multiline message carries its
    /// id and its time there and nowhere else.
    pub(crate) tags: MessageTags,
    /// The reference of the batch that held this one open, when it was nested.
    pub(crate) parent: Option<String>,
    /// The messages routed into this batch, in arrival order. History has each `msgid` once.
    pub(crate) messages: Vec<RawMessage>,
    /// How many lines had no room: the oldest of history, and the last of anything else.
    pub(crate) dropped: u64,
}

/// A batch still open, tracked from its `BATCH +ref type` line onward.
#[derive(Debug, Clone)]
struct OpenBatch {
    kind: String,
    params: Vec<String>,
    tags: MessageTags,
    parent: Option<String>,
    /// How much the buffered messages hold, counted by their text and tag values.
    bytes: usize,
    messages: VecDeque<RawMessage>,
    /// Every `msgid` already buffered in a page of history, so a server repeating a message is not
    /// stored twice. In any other batch a server may give all lines of one reply the same id. This
    /// never checks against anything outside the batch: that comparison belongs to whoever merges
    /// the closed batch into the model.
    seen: BTreeSet<String>,
    dropped: u64,
}

impl OpenBatch {
    /// Buffer a message. Over the limit history drops its oldest messages, and anything else what
    /// comes last.
    fn push(&mut self, message: RawMessage) {
        let is_history = is_history(&self.kind);
        if self.dropped > 0 && !is_history {
            self.dropped += 1;
            return;
        }
        if is_history
            && let Some(id) = message.tag("msgid")
            && !self.seen.insert(id.to_owned())
        {
            return;
        }
        self.bytes = self.bytes.saturating_add(weight(&message));
        self.messages.push_back(message);
        while self.messages.len() > MAX_BUFFERED || self.bytes > MAX_BUFFERED_BYTES {
            let dropped = if is_history {
                self.messages.pop_front()
            } else {
                self.messages.pop_back()
            };
            let Some(message) = dropped else { break };
            self.bytes = self.bytes.saturating_sub(weight(&message));
            if let Some(id) = message.tag("msgid") {
                self.seen.remove(id);
            }
            self.dropped += 1;
        }
    }

    fn into_closed(self) -> ClosedBatch {
        ClosedBatch {
            kind: self.kind,
            params: self.params,
            tags: self.tags,
            parent: self.parent,
            messages: self.messages.into(),
            dropped: self.dropped,
        }
    }
}

/// Open `BATCH` framing for one connection.
///
/// Batches are keyed by their reference tag rather than tracked as a single "current batch",
/// because sibling batches legally interleave on the wire: a line tagged for batch `1` can arrive
/// between two lines of batch `2`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Batches {
    by_reference: BTreeMap<String, OpenBatch>,
}

impl Batches {
    /// Handle a `BATCH +<ref> <type> [params...]` line, opening a new batch.
    ///
    /// A `batch` tag on this line names the outer batch this one nests inside, per the nesting
    /// rule that both the open and the close of an inner batch carry the outer's tag. A line that
    /// does not carry a `+ref` and a type is not a valid open and is silently ignored, since there
    /// is nothing safe to track from it.
    pub(crate) fn open(&mut self, message: &RawMessage) {
        let Some(reference) = message.param(0).and_then(|marker| marker.strip_prefix('+')) else {
            return;
        };
        let Some(kind) = message.param(1) else {
            return;
        };
        // reusing an open reference would drop whatever it had already collected, delivered neither
        // live nor as history, so the first batch under a name keeps it
        if self.by_reference.contains_key(reference) {
            return;
        }
        if self.by_reference.len() >= MAX_OPEN {
            return;
        }
        let params = message.params.get(2..).unwrap_or_default().to_vec();
        let parent = message.tag("batch").map(ToOwned::to_owned);
        let mut tags = message.tags.clone();
        // a server labels only the outermost batch of a reply, and what answers the label is inside
        if !tags.contains("label")
            && let Some(label) = parent.as_deref().and_then(|parent| self.label_of(parent))
        {
            tags.set(label);
        }
        self.by_reference.insert(
            reference.to_owned(),
            OpenBatch {
                kind: kind.to_owned(),
                params,
                tags,
                parent,
                bytes: 0,
                messages: VecDeque::new(),
                seen: BTreeSet::new(),
                dropped: 0,
            },
        );
    }

    /// Handle a `BATCH -<ref>` line, closing the batch and returning what it collected.
    ///
    /// Returns `None` for a reference we never opened. An unmatched close is a protocol violation
    /// on the server's part, and the defensive answer is to treat it as a no-op, not a panic.
    pub(crate) fn close(&mut self, message: &RawMessage) -> Option<ClosedBatch> {
        let reference = message.param(0)?.strip_prefix('-')?;
        self.by_reference
            .remove(reference)
            .map(OpenBatch::into_closed)
    }

    /// Route one message into the batch its `batch` tag names, if that batch is still open.
    ///
    /// Returns the message back when it carries no `batch` tag, or names a reference we are not
    /// holding open, so the caller can fall through to handling it as an ordinary live message.
    pub(crate) fn route(&mut self, mut message: RawMessage) -> Option<RawMessage> {
        let reference = message.tag("batch").map(ToOwned::to_owned);
        let Some(reference) = reference else {
            return Some(message);
        };
        let is_a = |kind: &str| {
            let batch = self.by_reference.get(&reference);
            batch.is_some_and(|batch| batch.kind.eq_ignore_ascii_case(kind))
        };
        let network = [NETSPLIT, NETJOIN].into_iter().find(|kind| is_a(kind));
        if let Some(kind) = network {
            message.tags.set(MessageTag::new(NETWORK_BATCH_TAG, kind));
        }
        // a member list or a netsplit can have any length, and its lines mean the same inside this
        // wrapper as outside it, so we hand them on as they arrive
        let is_passed_on = network.is_some() || is_a(LABELED_RESPONSE);
        if is_passed_on && self.history_of(&reference).is_none() {
            if let Some(label) = self.label_of(&reference) {
                message.tags.set(label);
            }
            return Some(message);
        }
        match self.by_reference.get_mut(&reference) {
            Some(batch) => {
                batch.push(message);
                None
            }
            None => Some(message),
        }
    }

    /// The chat whose history `reference` replays, when it or any batch that holds it open
    /// (directly or transitively) is a history batch.
    ///
    /// A message's `batch` tag names its innermost batch, which may itself be nested inside
    /// others, such as a `netsplit` batch replayed inside a `chathistory` one; a caller asking
    /// whether a message is replayed history needs the whole ancestor chain, not just the
    /// innermost link.
    pub(crate) fn history_of(&self, reference: &str) -> Option<&str> {
        self.chain(reference)
            .find(|batch| is_history(&batch.kind))
            .map(|batch| batch.params.first().map_or("", String::as_str))
    }

    fn label_of(&self, reference: &str) -> Option<MessageTag> {
        let label = self.by_reference.get(reference)?.tags.get("label")?;
        Some(MessageTag::new("label", label))
    }

    /// The batch a reference names, then each batch that holds the one before it open.
    fn chain<'a>(&'a self, reference: &str) -> impl Iterator<Item = &'a OpenBatch> {
        core::iter::successors(self.by_reference.get(reference), |batch| {
            self.by_reference.get(batch.parent.as_deref()?)
        })
        // a server could name two batches as each other's parent; no legitimate chain visits more
        // ancestors than there are batches open, so this bounds a cycle instead of looping forever
        .take(self.by_reference.len())
    }

    /// Drop every open batch outright, for a connection that just died.
    ///
    /// Nothing an unfinished batch was assembling is worth keeping: a reconnect asks the server
    /// for whatever it needs again and every batch starts fresh.
    pub(crate) fn drop_all(&mut self) {
        self.by_reference.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use obby_proto::MessageTag;

    fn open_line(reference: &str, kind: &str, params: &[&str]) -> RawMessage {
        let mut wire = Vec::from([alloc::format!("+{reference}"), kind.to_owned()]);
        wire.extend(params.iter().map(|param| (*param).to_owned()));
        RawMessage::new("BATCH", wire)
    }

    fn close_line(reference: &str) -> RawMessage {
        RawMessage::new("BATCH", [alloc::format!("-{reference}")])
    }

    fn tagged(mut message: RawMessage, key: &str, value: &str) -> RawMessage {
        message.tags.set(MessageTag::new(key, value));
        message
    }

    fn privmsg(target: &str, body: &str) -> RawMessage {
        RawMessage::new("PRIVMSG", [target, body])
    }

    #[test]
    fn reopening_a_reference_keeps_what_it_already_collected() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &["#chan"]));
        batches.route(tagged(privmsg("#chan", "one"), "batch", "a"));
        batches.open(&open_line("a", "netjoin", &[]));
        let closed = batches.close(&close_line("a")).expect("the batch is open");
        assert_eq!(closed.kind, "chathistory");
        assert_eq!(closed.messages.len(), 1);
    }

    #[test]
    fn a_server_cannot_open_unboundedly_many_batches() {
        let mut batches = Batches::default();
        for index in 0..MAX_OPEN + 10 {
            batches.open(&open_line(&alloc::format!("b{index}"), "chathistory", &[]));
        }
        assert!(batches.close(&close_line("b0")).is_some());
        assert!(
            batches
                .close(&close_line(&alloc::format!("b{MAX_OPEN}")))
                .is_none()
        );
    }

    #[test]
    fn opens_and_closes_a_batch_returning_its_messages_in_order() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &["#chan"]));
        assert!(
            batches
                .route(tagged(privmsg("#chan", "one"), "batch", "a"))
                .is_none()
        );
        assert!(
            batches
                .route(tagged(privmsg("#chan", "two"), "batch", "a"))
                .is_none()
        );

        let closed = batches.close(&close_line("a")).expect("batch was open");
        assert_eq!(closed.kind, "chathistory");
        assert_eq!(closed.messages.len(), 2);
        assert_eq!(closed.messages[0].trailing(), Some("one"));
        assert_eq!(closed.messages[1].trailing(), Some("two"));
    }

    #[test]
    fn a_nested_batch_is_within_its_ancestor_at_any_depth() {
        let mut batches = Batches::default();
        batches.open(&open_line("outer", "chathistory", &["#chan"]));
        batches.open(&tagged(
            open_line("inner", "netsplit", &[]),
            "batch",
            "outer",
        ));
        batches.open(&open_line("apart", "netsplit", &[]));

        assert_eq!(batches.history_of("inner"), Some("#chan"));
        assert_eq!(batches.history_of("outer"), Some("#chan"));
        assert_eq!(batches.history_of("apart"), None);
        assert_eq!(batches.history_of("nonexistent"), None);
    }

    #[test]
    fn two_batches_naming_each_other_as_parent_still_end() {
        let mut batches = Batches::default();
        batches.open(&tagged(open_line("a", "netsplit", &[]), "batch", "b"));
        batches.open(&tagged(open_line("b", "netsplit", &[]), "batch", "a"));
        assert_eq!(batches.history_of("a"), None);
    }

    #[test]
    fn a_reply_to_our_command_is_handed_on_line_by_line() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "labeled-response", &[]));
        assert!(
            batches
                .route(tagged(privmsg("#chan", "one"), "batch", "a"))
                .is_some()
        );
    }

    #[test]
    fn a_batch_holds_a_bounded_number_of_bytes() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &["#chan"]));
        let long = "x".repeat(8000);
        for _ in 0..200 {
            batches.route(tagged(privmsg("#chan", &long), "batch", "a"));
        }
        let closed = batches.close(&close_line("a")).expect("batch was open");
        assert_eq!(closed.messages.len() as u64 + closed.dropped, 200);
        assert!(closed.messages.len() * 8000 <= MAX_BUFFERED_BYTES);
    }

    #[test]
    fn a_message_with_no_batch_tag_is_returned_unchanged() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &[]));
        let message = privmsg("#chan", "hello");
        let returned = batches
            .route(message.clone())
            .expect("an unbatched message is handed back");
        assert_eq!(returned, message);
    }

    #[test]
    fn closing_a_reference_never_opened_returns_none() {
        let mut batches = Batches::default();
        assert!(batches.close(&close_line("nonexistent")).is_none());
    }

    #[test]
    fn a_batch_left_open_when_the_connection_drops_is_forgotten() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &[]));
        batches.drop_all();
        assert!(batches.close(&close_line("a")).is_none());
    }

    #[test]
    fn deduplicates_by_msgid_within_one_batch() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &[]));
        let first = tagged(
            tagged(privmsg("#chan", "hello"), "msgid", "m1"),
            "batch",
            "a",
        );
        let repeat = first.clone();
        batches.route(first);
        batches.route(repeat);

        let closed = batches.close(&close_line("a")).expect("batch was open");
        assert_eq!(closed.messages.len(), 1);
    }

    #[test]
    fn over_the_limit_history_keeps_its_newest_messages_and_a_message_its_start() {
        for (kind, kept) in [("chathistory", 2..=1025), ("draft/multiline", 0..=1023)] {
            let mut batches = Batches::default();
            batches.open(&open_line("a", kind, &[]));
            for n in 0..=1025 {
                let line = privmsg("#chan", &alloc::format!("{n}"));
                batches.route(tagged(line, "batch", "a"));
            }
            let closed = batches.close(&close_line("a")).expect("batch was open");
            let texts: Vec<&str> = closed.messages.iter().filter_map(|m| m.param(1)).collect();
            let kept: Vec<String> = kept.map(|n| alloc::format!("{n}")).collect();
            assert_eq!(texts, kept, "{kind}");
            assert_eq!(closed.dropped, 2);
        }
    }

    #[test]
    fn preserves_the_parameters_from_the_open_line() {
        let mut batches = Batches::default();
        batches.open(&open_line("a", "chathistory", &["#chan", "extra"]));
        let closed = batches.close(&close_line("a")).expect("batch was open");
        assert_eq!(closed.params, ["#chan".to_owned(), "extra".to_owned()]);
    }
}
