//! Cutting what somebody typed into lines a server takes.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What marks the start and the end of a code block.
const FENCE: &str = "```";

/// How much of the language name after an opening fence we repeat.
const MAX_FENCE_INFO_BYTES: usize = 32;

/// The least a batch has to hold for a code block to survive being split.
const MIN_LINES_FOR_FENCES: usize = 4;

/// The least room for text we work with, whatever a server says.
const MIN_LINE_BYTES: usize = 64;

/// How much one batch may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BatchLimits {
    pub(super) lines: usize,
    pub(super) bytes: usize,
}

impl BatchLimits {
    /// Read `max-bytes=4096,max-lines=15`, the value of the `draft/multiline` capability.
    ///
    /// `None` when it leaves too little room to carry anything.
    pub(super) fn parse(value: &str) -> Option<Self> {
        let limit = |name: &str| {
            value
                .split(',')
                .filter_map(|entry| entry.split_once('='))
                .find(|(key, _)| *key == name)
                .and_then(|(_, limit)| limit.parse::<usize>().ok())
        };
        let limits = Self {
            lines: limit("max-lines").unwrap_or(usize::MAX),
            bytes: limit("max-bytes")?,
        };
        (limits.lines >= 2 && limits.bytes >= 4 * MIN_LINE_BYTES).then_some(limits)
    }
}

/// One line on the wire, and whether it continues the one before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Piece {
    pub(super) text: String,
    pub(super) continues: bool,
}

impl Piece {
    pub(super) fn line(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            continues: false,
        }
    }

    /// What it takes out of a batch, counting the line break the reader puts back.
    fn cost(&self) -> usize {
        self.text.len() + 1
    }
}

/// The lines of a text, blank ones between others included.
pub(super) fn lines_of(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_end_matches('\n');
    if text.trim().is_empty() {
        return Vec::new();
    }
    text.split('\n').map(ToString::to_string).collect()
}

/// Cut one line into pieces of at most `max` bytes, between characters and after a space when one
/// is near.
pub(super) fn cut(line: &str, max: usize) -> Vec<Piece> {
    let max = max.max(MIN_LINE_BYTES);
    let mut pieces = Vec::new();
    let mut rest = line;
    while rest.len() > max {
        let end = (0..=max)
            .rev()
            .find(|at| rest.is_char_boundary(*at))
            .unwrap_or(max);
        let end = rest
            .get(..end)
            .and_then(|head| head.rfind(' '))
            .map(|space| space + 1)
            .filter(|after_space| *after_space > end / 2)
            .unwrap_or(end);
        let Some((head, tail)) = rest.split_at_checked(end) else {
            break;
        };
        pieces.push(Piece {
            text: head.to_string(),
            continues: !pieces.is_empty(),
        });
        rest = tail;
    }
    pieces.push(Piece {
        text: rest.to_string(),
        continues: !pieces.is_empty(),
    });
    pieces
}

/// The opening line of the code block we are in after this line, if we are in one.
fn fence_after(open: Option<&str>, line: &str) -> Option<String> {
    let Some(info) = line.trim().strip_prefix(FENCE) else {
        return open.map(ToString::to_string);
    };
    match open {
        Some(open) => (!info.is_empty()).then(|| open.to_string()),
        // a fence and its end on one line is code inside a sentence
        None if info.contains('`') => None,
        None if info.len() > MAX_FENCE_INFO_BYTES => Some(FENCE.to_string()),
        None => Some(alloc::format!("{FENCE}{info}")),
    }
}

/// Pack the lines of a text into batches a server takes whole.
///
/// A server refuses a batch over its limits altogether. When a code block crosses from one batch
/// into the next we close it and open it again, so each message shows as code on its own.
pub(super) fn batches(lines: &[String], line_bytes: usize, limits: BatchLimits) -> Vec<Vec<Piece>> {
    let line_bytes = line_bytes.min(limits.bytes / 2);
    let keeps_fences = limits.lines >= MIN_LINES_FOR_FENCES;
    let mut batches = Vec::new();
    let mut current: Vec<Piece> = Vec::new();
    let mut bytes = 0;
    let mut open: Option<String> = None;

    for line in lines {
        let after = if keeps_fences {
            fence_after(open.as_deref(), line)
        } else {
            None
        };
        for piece in cut(line, line_bytes) {
            // while a code block is open we keep room for the line that closes it
            let closing = usize::from(after.is_some());
            let fits = current.len() + 1 + closing <= limits.lines
                && bytes + piece.cost() + closing * (FENCE.len() + 1) <= limits.bytes;
            if fits || current.is_empty() {
                bytes += piece.cost();
                current.push(piece);
                continue;
            }
            current.extend(open.as_ref().map(|_| Piece::line(FENCE)));
            batches.push(core::mem::take(&mut current));
            current.extend(open.as_ref().map(Piece::line));
            current.push(Piece::line(piece.text));
            bytes = current.iter().map(Piece::cost).sum();
        }
        open = after;
    }
    batches.push(current);
    // a server refuses a batch of nothing but blank lines
    batches.retain(|batch| batch.iter().any(|piece| !piece.text.trim().is_empty()));
    batches
}

/// The messages a text becomes when each may hold line breaks and at most `max` bytes.
#[cfg(feature = "e2ee")]
pub(super) fn packed(lines: &[String], max: usize) -> Vec<Piece> {
    let limits = BatchLimits {
        lines: usize::MAX,
        bytes: max,
    };
    // two pieces of a line cut at this length fill a message, line breaks included
    let messages = batches(lines, max / 2 - 1, limits);
    let whole = |pieces: &Vec<Piece>| Piece::line(joined(pieces));
    messages.iter().map(whole).collect()
}

/// What a reader sees once the pieces are put back together.
pub(super) fn joined(pieces: &[Piece]) -> String {
    let mut text = String::new();
    for (index, piece) in pieces.iter().enumerate() {
        if index > 0 && !piece.continues {
            text.push('\n');
        }
        text.push_str(&piece.text);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: BatchLimits = BatchLimits {
        lines: 5,
        bytes: 1000,
    };

    fn split(text: &str, limits: BatchLimits) -> Vec<String> {
        batches(&lines_of(text), 400, limits)
            .iter()
            .map(|batch| {
                assert!(batch.len() <= limits.lines, "{batch:?}");
                assert!(batch.iter().map(Piece::cost).sum::<usize>() <= limits.bytes);
                assert!(!batch[0].continues, "a batch never starts mid-line");
                joined(batch)
            })
            .collect()
    }

    #[test]
    fn a_long_line_is_cut_between_characters_and_reads_the_same_again() {
        let text = "héllo wörld ✨ ".repeat(200);
        for max in 64..80 {
            let pieces = cut(&text, max);
            assert!(pieces.iter().all(|piece| piece.text.len() <= max));
            assert_eq!(joined(&pieces), text);
        }
        let unbroken = "✨".repeat(300);
        assert_eq!(joined(&cut(&unbroken, 100)), unbroken);
    }

    #[test]
    fn blank_lines_between_others_are_kept() {
        assert_eq!(split("a\r\n\r\n\rb\n\n", LIMITS), ["a\n\n\nb"]);
        assert_eq!(lines_of(" \n\n"), [] as [String; 0]);
    }

    #[test]
    fn a_batch_stays_within_both_limits() {
        let many = (0..12).map(|n| n.to_string()).collect::<Vec<_>>();
        let parts = split(&many.join("\n"), LIMITS);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts.join("\n"), many.join("\n"));

        let wide = split(&"x".repeat(5000), LIMITS);
        assert_eq!(wide.concat(), "x".repeat(5000));
    }

    #[test]
    fn a_batch_of_blank_lines_is_not_sent() {
        let text = alloc::format!("a{}b", "\n".repeat(20));
        assert!(
            split(&text, LIMITS)
                .iter()
                .all(|part| !part.trim().is_empty())
        );
    }

    #[test]
    fn a_code_block_is_closed_and_opened_again_around_a_split() {
        let text = "```rust\n1\n2\n3\n4\n5\n6\n```\nafter";
        assert_eq!(
            split(text, LIMITS),
            ["```rust\n1\n2\n3\n```", "```rust\n4\n5\n6\n```", "after",]
        );
        assert_eq!(split("```inline``` text", LIMITS), ["```inline``` text"]);
    }

    #[test]
    fn every_size_of_code_block_leaves_the_fences_balanced() {
        for count in 1..40 {
            let body: Vec<String> = (0..count).map(|n| n.to_string()).collect();
            let text = alloc::format!("intro\n```\n{}\n```\nend", body.join("\n"));
            for part in split(&text, LIMITS) {
                assert_eq!(part.matches(FENCE).count() % 2, 0, "{part:?}");
            }
        }
    }

    #[test]
    fn limits_come_from_the_capability_and_a_useless_one_is_ignored() {
        assert_eq!(
            BatchLimits::parse("max-bytes=4096,max-lines=15"),
            Some(BatchLimits {
                lines: 15,
                bytes: 4096
            })
        );
        assert!(BatchLimits::parse("max-bytes=40000").is_some());
        for useless in [
            "",
            "max-lines=5",
            "max-bytes=10",
            "max-bytes=4096,max-lines=1",
        ] {
            assert_eq!(BatchLimits::parse(useless), None, "{useless}");
        }
    }
}
