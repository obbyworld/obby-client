//! Session descriptions larger than one line: cutting ours up and joining theirs.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::voice::{ChunkMeta, RTC_TAG, Signal, write_json_string};

/// How many bytes of tags one line may carry, from the `@` to the space after them.
///
/// ObbyIRCd refuses a line with more than 8191, and we keep some of that free.
const MAX_TAG_SECTION: usize = 7_800;

/// The media server drops a description cut into more parts than this.
const MAX_PARTS_SENT: usize = 64;

/// The media server cuts into slices of 2000 bytes with no limit of its own on how many, and a full
/// room can take more than the 64 it accepts from us.
const MAX_PARTS_RECEIVED: usize = 256;
const MAX_SETS: usize = 4;
const MAX_BYTES_HELD: usize = 512 * 1024;
const IDLE_MS: u64 = 60_000;

/// The JSON of every frame that carries this offer or answer, in order.
///
/// `None` when it is larger than the media server accepts.
pub(crate) fn split(signal: &Signal, sdp: &str, id: &str) -> Option<Vec<String>> {
    let whole = signal.to_json();
    if tag_section(&whole) <= MAX_TAG_SECTION {
        return Some(alloc::vec![whole]);
    }
    let part = |sdp: &str, seq: usize, total: usize| {
        let chunk = ChunkMeta {
            id: id.to_string(),
            seq: u32::try_from(seq).unwrap_or(u32::MAX),
            total: u32::try_from(total).unwrap_or(u32::MAX),
        };
        signal.part_json(sdp, &chunk)
    };
    let room = MAX_TAG_SECTION
        .checked_sub(tag_section(&part("", MAX_PARTS_SENT, MAX_PARTS_SENT)))
        .filter(|room| *room > 0)?;
    let slices = slices(sdp, room);
    if slices.len() > MAX_PARTS_SENT {
        return None;
    }
    let total = slices.len();
    Some(
        slices
            .into_iter()
            .enumerate()
            .map(|(seq, slice)| part(slice, seq, total))
            .collect(),
    )
}

/// How many bytes the tag section of a line takes when it carries this JSON.
fn tag_section(json: &str) -> usize {
    "@= ".len() + RTC_TAG.len() + escaped_len(json)
}

fn escaped_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            ';' | ' ' | '\\' | '\r' | '\n' => 2,
            c => c.len_utf8(),
        })
        .sum()
}

/// Cut text into slices that each take at most `room` bytes once JSON and the tag have escaped it.
fn slices(text: &str, room: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quoted = String::new();
    let (mut start, mut used) = (0, 0);
    for (at, c) in text.char_indices() {
        quoted.clear();
        write_json_string(c.encode_utf8(&mut [0; 4]), &mut quoted);
        let cost = escaped_len(&quoted).saturating_sub(2);
        if used + cost > room && at > start {
            out.extend(text.get(start..at));
            (start, used) = (at, 0);
        }
        used += cost;
    }
    out.extend(text.get(start..));
    out
}

#[derive(Debug)]
struct Partial {
    id: String,
    /// The signal the first part to arrive came as, whose description we replace at the end.
    offer: bool,
    total: u32,
    parts: BTreeMap<u32, Signal>,
    touched_ms: u64,
}

impl Partial {
    fn bytes(&self) -> usize {
        self.parts
            .values()
            .filter_map(Signal::sdp)
            .map(str::len)
            .sum()
    }

    fn join(mut self) -> Option<Signal> {
        let sdp = self.parts.values().filter_map(Signal::sdp).collect();
        // the hints ride on the first part
        self.parts.remove(&0)?.with_sdp(sdp)
    }
}

/// The descriptions we hold some parts of.
#[derive(Debug, Default)]
pub(crate) struct Joiner {
    partials: Vec<Partial>,
}

impl Joiner {
    /// Take one part, giving back the whole signal once every part is here.
    pub(crate) fn push(&mut self, chunk: ChunkMeta, signal: Signal, now_ms: u64) -> Option<Signal> {
        let offer = matches!(signal, Signal::Offer { .. });
        let total = usize::try_from(chunk.total).unwrap_or(usize::MAX);
        if chunk.seq >= chunk.total || total > MAX_PARTS_RECEIVED {
            return None;
        }
        let held: usize = self.partials.iter().map(Partial::bytes).sum();
        let at = match self.partials.iter().position(|set| set.id == chunk.id) {
            Some(at) => at,
            None if self.partials.len() < MAX_SETS => {
                self.partials.push(Partial {
                    id: chunk.id,
                    offer,
                    total: chunk.total,
                    parts: BTreeMap::new(),
                    touched_ms: now_ms,
                });
                self.partials.len() - 1
            }
            None => return None,
        };
        let set = self.partials.get_mut(at)?;
        if set.total != chunk.total || set.offer != offer {
            return None;
        }
        if held + signal.sdp().map_or(0, str::len) > MAX_BYTES_HELD {
            self.partials.remove(at);
            return None;
        }
        set.touched_ms = now_ms;
        set.parts.entry(chunk.seq).or_insert(signal);
        if set.parts.len() < total {
            return None;
        }
        self.partials.remove(at).join()
    }

    /// When the next unfinished description has waited long enough to be given up on.
    pub(crate) fn due(&self) -> Option<u64> {
        self.partials
            .iter()
            .map(|set| set.touched_ms.saturating_add(IDLE_MS))
            .min()
    }

    pub(crate) fn expire(&mut self, now_ms: u64) {
        self.partials
            .retain(|set| set.touched_ms.saturating_add(IDLE_MS) > now_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(sdp: &str) -> Signal {
        Signal::Offer {
            sdp: sdp.to_string(),
            tracks: None,
        }
    }

    fn chunk(id: &str, seq: u32, total: u32) -> ChunkMeta {
        ChunkMeta {
            id: id.to_string(),
            seq,
            total,
        }
    }

    #[test]
    fn a_description_that_fits_goes_out_as_it_is() {
        let signal = offer("v=0\r\n");
        assert_eq!(
            split(&signal, "v=0\r\n", "1"),
            Some(alloc::vec![signal.to_json()])
        );
    }

    #[test]
    fn no_slice_is_larger_than_its_room_or_cuts_a_character() {
        let text = "a;b c\\d\"e\r\n\t\u{1}👍é".repeat(50);
        let cut = slices(&text, 40);
        assert_eq!(cut.concat(), text);
        for slice in cut {
            let mut quoted = String::new();
            write_json_string(slice, &mut quoted);
            assert!(escaped_len(&quoted) - 2 <= 40, "{slice:?}");
        }
    }

    #[test]
    fn a_set_of_parts_with_an_impossible_shape_is_refused() {
        let mut joiner = Joiner::default();
        for (seq, total) in [(0, 0), (2, 2), (0, 257), (0, u32::MAX)] {
            assert_eq!(
                joiner.push(chunk("a", seq, total), offer("x"), 0),
                None,
                "{seq}/{total}"
            );
        }
        assert!(joiner.partials.is_empty());
    }

    #[test]
    fn a_part_that_disagrees_with_its_set_changes_nothing() {
        let mut joiner = Joiner::default();
        joiner.push(chunk("a", 0, 2), offer("x"), 0);
        joiner.push(chunk("a", 1, 3), offer("y"), 0);
        let answer = Signal::Answer {
            sdp: "z".to_string(),
            tracks: None,
        };
        joiner.push(chunk("a", 1, 2), answer, 0);
        assert_eq!(
            joiner.push(chunk("a", 1, 2), offer("b"), 0),
            Some(offer("xb"))
        );
    }

    #[test]
    fn unfinished_sets_are_bounded_in_number_and_in_bytes() {
        let mut joiner = Joiner::default();
        for id in ["a", "b", "c", "d", "e"] {
            joiner.push(chunk(id, 0, 2), offer("x"), 0);
        }
        assert_eq!(joiner.partials.len(), MAX_SETS);

        let mut joiner = Joiner::default();
        let large = offer(&"x".repeat(8_000));
        for seq in 0..200 {
            joiner.push(chunk("a", seq, 256), large.clone(), 0);
            let held: usize = joiner.partials.iter().map(Partial::bytes).sum();
            assert!(held <= MAX_BYTES_HELD);
        }
    }

    #[test]
    fn a_set_that_stops_growing_is_given_up_on() {
        let mut joiner = Joiner::default();
        joiner.push(chunk("a", 0, 3), offer("x"), 0);
        joiner.push(chunk("a", 1, 3), offer("y"), 1_000);
        assert_eq!(joiner.due(), Some(1_000 + IDLE_MS));
        joiner.expire(IDLE_MS);
        assert_eq!(joiner.partials.len(), 1);
        joiner.expire(1_000 + IDLE_MS);
        assert_eq!(joiner.due(), None);
    }
}
