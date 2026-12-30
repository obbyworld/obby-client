//! Putting a value back together from the fragments it was sent in.

use alloc::string::String;
use alloc::vec::Vec;

use super::wire::{Fragment, MAX_VALUE};

/// The most fragments one value may take. The web client drops anything longer.
const MAX_FRAGMENTS: usize = 64;

/// A stream that gains nothing for this long is given up. A server can take many seconds over each
/// large line, so the whole of a long message has no limit of its own.
const STREAM_TTL_MS: u64 = 30_000;

const MAX_STREAMS: usize = 64;

/// One person cannot take every place, or they could stop everyone else's long messages.
const MAX_STREAMS_PER_SENDER: usize = 8;

const MAX_ID: usize = 64;

/// Whose fragments a stream holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Sender {
    pub(super) nick: String,
    /// Nobody waits for these: a handshake, a message of our own, or one replayed from history,
    /// whose other half can come with the next page.
    pub(super) silent: bool,
}

struct Stream {
    sender: Sender,
    id: String,
    grew_ms: u64,
    slices: Vec<Option<String>>,
}

/// The values still missing a fragment.
#[derive(Default)]
pub(super) struct Reassembler {
    streams: Vec<Stream>,
    lost: Vec<String>,
}

impl Reassembler {
    /// Take one fragment, and hand back the whole value when it was the last one missing.
    ///
    /// Streams belong to their sender, so nobody can add a piece to somebody else's. When every
    /// place is taken, the oldest stream of somebody `is_known` does not name makes room.
    pub(super) fn add(
        &mut self,
        sender: &Sender,
        fragment: Fragment,
        now_ms: u64,
        is_known: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let Some(index) = self.stream(sender, &fragment, now_ms, is_known) else {
            // the first fragment speaks for the rest, so a refused message is reported once
            if fragment.index == 0 {
                self.lose(sender.clone());
            }
            return None;
        };
        let stream = self.streams.get_mut(index)?;
        if stream.slices.len() != fragment.total {
            return None;
        }
        let slice = stream.slices.get_mut(fragment.index)?;
        if slice.is_none() {
            *slice = Some(fragment.slice);
            stream.grew_ms = now_ms;
        }
        if stream.slices.iter().any(Option::is_none) {
            return None;
        }
        Some(
            self.streams
                .remove(index)
                .slices
                .into_iter()
                .flatten()
                .collect(),
        )
    }

    /// Where the fragment belongs, in a new stream if it is the first of its own to arrive.
    fn stream(
        &mut self,
        sender: &Sender,
        fragment: &Fragment,
        now_ms: u64,
        is_known: impl Fn(&str) -> bool,
    ) -> Option<usize> {
        if fragment.total > MAX_FRAGMENTS
            || fragment.id.len() > MAX_ID
            || fragment.slice.len() > MAX_VALUE
        {
            return None;
        }
        let is_theirs = |stream: &Stream| stream.sender == *sender;
        let held = self
            .streams
            .iter()
            .position(|stream| is_theirs(stream) && stream.id == fragment.id);
        if held.is_some() {
            return held;
        }
        if self.streams.iter().filter(|held| is_theirs(held)).count() >= MAX_STREAMS_PER_SENDER {
            return None;
        }
        if self.streams.len() >= MAX_STREAMS {
            let is_unknown = |stream: &Stream| !is_known(&stream.sender.nick);
            let oldest = self.streams.iter().position(is_unknown)?;
            let evicted = self.streams.remove(oldest);
            self.lose(evicted.sender);
        }
        self.streams.push(Stream {
            sender: sender.clone(),
            id: fragment.id.clone(),
            grew_ms: now_ms,
            slices: alloc::vec![None; fragment.total],
        });
        Some(self.streams.len() - 1)
    }

    fn lose(&mut self, sender: Sender) {
        if !sender.silent {
            self.lost.push(sender.nick);
        }
    }

    pub(super) fn expire(&mut self, now_ms: u64) {
        let given_up: Vec<Stream> = self
            .streams
            .extract_if(.., |stream| {
                now_ms.saturating_sub(stream.grew_ms) >= STREAM_TTL_MS
            })
            .collect();
        for stream in given_up {
            self.lose(stream.sender);
        }
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.streams
            .iter()
            .map(|stream| stream.grew_ms.saturating_add(STREAM_TTL_MS))
            .min()
    }

    /// Who sent a message that will never be whole, once for each.
    pub(super) fn take_lost(&mut self) -> Vec<String> {
        core::mem::take(&mut self.lost)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    const NOBODY: fn(&str) -> bool = |_| false;

    fn piece(id: &str, index: usize, total: usize, slice: &str) -> Fragment {
        Fragment {
            id: id.to_string(),
            index,
            total,
            slice: slice.to_string(),
        }
    }

    fn from(nick: &str) -> Sender {
        Sender {
            nick: nick.to_string(),
            silent: false,
        }
    }

    #[test]
    fn a_value_comes_back_whole_in_any_order_and_despite_a_repeat() {
        let mut held = Reassembler::default();
        for index in [2, 0, 0] {
            let slice = ["a", "b", "c"][index];
            assert_eq!(
                held.add(&from("bob"), piece("a", index, 3, slice), 0, NOBODY),
                None
            );
        }
        let whole = held.add(&from("bob"), piece("a", 1, 3, "b"), 0, NOBODY);
        assert_eq!(whole.as_deref(), Some("abc"));
        held.expire(1_000_000);
        assert_eq!((held.next_deadline(), held.take_lost().len()), (None, 0));
    }

    #[test]
    fn nobody_can_add_to_another_senders_stream() {
        let mut held = Reassembler::default();
        held.add(&from("bob"), piece("a", 0, 2, "real"), 0, NOBODY);
        let fake = held.add(&from("mallory"), piece("a", 1, 2, "fake"), 0, NOBODY);
        assert_eq!(fake, None);
        let whole = held.add(&from("bob"), piece("a", 1, 2, "!"), 0, NOBODY);
        assert_eq!(whole.as_deref(), Some("real!"));
    }

    #[test]
    fn a_slow_server_does_not_cut_a_long_message_short() {
        let mut held = Reassembler::default();
        for index in 0..4 {
            let now_ms = index as u64 * 29_000;
            held.expire(now_ms);
            let whole = held.add(&from("bob"), piece("a", index, 5, "a"), now_ms, NOBODY);
            assert_eq!(whole, None);
            assert_eq!(held.next_deadline(), Some(now_ms + STREAM_TTL_MS));
        }
        let whole = held.add(&from("bob"), piece("a", 4, 5, "a"), 0, NOBODY);
        assert_eq!(whole.as_deref(), Some("aaaaa"));
    }

    #[test]
    fn a_stream_that_stops_growing_is_reported_as_lost_once() {
        let mut held = Reassembler::default();
        held.add(&from("bob"), piece("a", 0, 2, "a"), 1_000, NOBODY);
        assert_eq!(held.next_deadline(), Some(31_000));
        held.add(&from("bob"), piece("a", 0, 2, "a"), 2_000, NOBODY);
        held.expire(30_999);
        assert_eq!(held.take_lost(), [""; 0]);
        held.expire(31_000);
        assert_eq!(held.take_lost(), ["bob"]);
        assert_eq!((held.next_deadline(), held.take_lost().len()), (None, 0));
    }

    #[test]
    fn a_stream_nobody_waits_for_is_given_up_in_silence() {
        let mut held = Reassembler::default();
        let silent = Sender {
            silent: true,
            ..from("bob")
        };
        held.add(&silent, piece("a", 0, 2, "a"), 0, NOBODY);
        held.expire(STREAM_TTL_MS);
        assert_eq!((held.streams.len(), held.take_lost().len()), (0, 0));
    }

    #[test]
    fn a_message_we_cannot_hold_is_reported_once() {
        for total in [MAX_FRAGMENTS + 1, usize::MAX] {
            let mut held = Reassembler::default();
            for index in 0..MAX_FRAGMENTS {
                held.add(&from("bob"), piece("a", index, total, "a"), 0, NOBODY);
            }
            assert_eq!((held.streams.len(), held.take_lost().len()), (0, 1));
        }
        let mut held = Reassembler::default();
        held.add(&from("bob"), piece(&"i".repeat(65), 0, 2, "a"), 0, NOBODY);
        let long = "x".repeat(MAX_VALUE + 1);
        held.add(&from("bob"), piece("a", 0, 2, &long), 0, NOBODY);
        assert_eq!((held.streams.len(), held.take_lost().len()), (0, 2));
    }

    #[test]
    fn one_sender_takes_a_few_places_and_everybody_together_a_few_more() {
        let mut held = Reassembler::default();
        for stream in 0..100 {
            held.add(
                &from("bob"),
                piece(&stream.to_string(), 0, 2, "a"),
                0,
                NOBODY,
            );
        }
        assert_eq!(held.streams.len(), MAX_STREAMS_PER_SENDER);
        assert_eq!(held.take_lost().len(), 100 - MAX_STREAMS_PER_SENDER);
        for sender in 0..100 {
            held.add(&from(&sender.to_string()), piece("a", 0, 2, "a"), 0, NOBODY);
        }
        assert_eq!(held.streams.len(), MAX_STREAMS);
    }

    #[test]
    fn strangers_cannot_push_out_somebody_we_encrypt_with() {
        let mut held = Reassembler::default();
        let is_bob = |nick: &str| nick == "bob";
        held.add(&from("bob"), piece("a", 0, 2, "a"), 0, is_bob);
        for sender in 0..100 {
            held.add(&from(&sender.to_string()), piece("a", 0, 2, "a"), 0, is_bob);
        }
        let lost = held.take_lost();
        assert_eq!(lost.first().map(String::as_str), Some("0"), "oldest first");
        assert_eq!(lost.len(), 101 - MAX_STREAMS);
        let whole = held.add(&from("bob"), piece("a", 1, 2, "b"), 0, is_bob);
        assert_eq!(whole.as_deref(), Some("ab"));

        let everybody = |_: &str| true;
        held.add(&from("carol"), piece("a", 0, 2, "a"), 0, everybody);
        held.take_lost();
        held.add(&from("dave"), piece("a", 0, 2, "a"), 0, everybody);
        assert_eq!(held.take_lost(), ["dave"], "nobody has to make room");
    }

    #[test]
    fn a_stream_whose_length_changes_never_completes() {
        let mut held = Reassembler::default();
        for (index, total) in [(0, 2), (1, 3), (0, 1)] {
            let whole = held.add(&from("bob"), piece("a", index, total, "a"), 0, NOBODY);
            assert_eq!(whole, None);
        }
    }
}
