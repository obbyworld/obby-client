//! Session descriptions larger than one line: cutting ours up and joining theirs.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::json::write_json_string;
use crate::voice::{ChunkMeta, RTC_TAG, VoiceSignal};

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

/// The JSON of every frame that carries this offer or answer, in order.
///
/// `None` when it is larger than the media server accepts.
pub(crate) fn split(signal: &VoiceSignal, sdp: &str, id: &str) -> Option<Vec<String>> {
    let whole = signal.description_json(sdp, None);
    if tag_section(&whole) <= MAX_TAG_SECTION {
        return Some(alloc::vec![whole]);
    }
    let part = |sdp: &str, seq: usize, total: usize| {
        let chunk = ChunkMeta {
            id: id.to_string(),
            seq: u32::try_from(seq).unwrap_or(u32::MAX),
            total: u32::try_from(total).unwrap_or(u32::MAX),
        };
        signal.description_json(sdp, Some(&chunk))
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
    parts: BTreeMap<u32, VoiceSignal>,
}

impl Partial {
    fn bytes(&self) -> usize {
        self.parts
            .values()
            .filter_map(VoiceSignal::sdp)
            .map(str::len)
            .sum()
    }

    fn join(mut self) -> Option<VoiceSignal> {
        let sdp = self.parts.values().filter_map(VoiceSignal::sdp).collect();
        // the hints ride on the first part
        self.parts.remove(&0)?.with_sdp(sdp)
    }
}

/// The descriptions we hold some parts of, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Joiner {
    partials: Vec<Partial>,
}

impl Joiner {
    /// Take one part, giving back the whole signal once every part is here.
    ///
    /// The oldest descriptions make room when there are too many, or too much in them.
    pub(crate) fn push(&mut self, chunk: &ChunkMeta, signal: VoiceSignal) -> Option<VoiceSignal> {
        let offer = matches!(signal, VoiceSignal::Offer { .. });
        let total = usize::try_from(chunk.total).unwrap_or(usize::MAX);
        if chunk.seq >= chunk.total || total > MAX_PARTS_RECEIVED {
            return None;
        }
        if !self.partials.iter().any(|set| set.id == chunk.id) {
            if self.partials.len() == MAX_SETS {
                self.partials.remove(0);
            }
            self.partials.push(Partial {
                id: chunk.id.clone(),
                offer,
                total: chunk.total,
                parts: BTreeMap::new(),
            });
        }
        let set = self.partials.iter_mut().find(|set| set.id == chunk.id)?;
        if set.total != chunk.total || set.offer != offer {
            return None;
        }
        set.parts.entry(chunk.seq).or_insert(signal);
        while self.partials.iter().map(Partial::bytes).sum::<usize>() > MAX_BYTES_HELD {
            self.partials.remove(0);
        }
        let at = self.partials.iter().position(|set| set.id == chunk.id)?;
        if self.partials.get(at)?.parts.len() < total {
            return None;
        }
        self.partials.remove(at).join()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(sdp: &str) -> VoiceSignal {
        VoiceSignal::Offer {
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
            Some(alloc::vec![
                r#"{"type":"offer","sdp":"v=0\r\n"}"#.to_string()
            ])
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
                joiner.push(&chunk("a", seq, total), offer("x")),
                None,
                "{seq}/{total}"
            );
        }
        assert!(joiner.partials.is_empty());
    }

    #[test]
    fn a_part_that_disagrees_with_its_set_changes_nothing() {
        let mut joiner = Joiner::default();
        joiner.push(&chunk("a", 0, 2), offer("x"));
        joiner.push(&chunk("a", 1, 3), offer("y"));
        let answer = VoiceSignal::Answer {
            sdp: "z".to_string(),
            tracks: None,
        };
        joiner.push(&chunk("a", 1, 2), answer);
        assert_eq!(
            joiner.push(&chunk("a", 1, 2), offer("b")),
            Some(offer("xb"))
        );
    }

    #[test]
    fn unfinished_sets_are_bounded_in_number_and_in_bytes() {
        let mut joiner = Joiner::default();
        for id in ["a", "b", "c", "d", "e"] {
            joiner.push(&chunk(id, 0, 2), offer("x"));
        }
        assert_eq!(joiner.partials.len(), MAX_SETS);
        assert_eq!(
            joiner.push(&chunk("e", 1, 2), offer("y")),
            Some(offer("xy")),
            "the newest set takes the place of the oldest"
        );

        let mut joiner = Joiner::default();
        let large = offer(&"x".repeat(8_000));
        for seq in 0..200 {
            joiner.push(&chunk("a", seq, 256), large.clone());
            let held: usize = joiner.partials.iter().map(Partial::bytes).sum();
            assert!(held <= MAX_BYTES_HELD);
        }
    }
}
