//! Holding back what would arrive faster than a server takes it.
//!
//! A server lets a client send a burst and then about one command a second, and it disconnects one
//! that keeps going. Everything that can come in bulk waits here, the most urgent first.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use obby_proto::RawMessage;

/// What one line costs, and how much we may spend ahead of the clock.
const LINE_MS: u64 = 1_000;
const BURST_MS: u64 = 10_000;

/// A line costs the same again for every so many bytes, the way `UnrealIRCd` counts them.
const BYTES_AT_ONE_COST: usize = 90;

/// Which queue a line waits in. The first one here goes out first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Lane {
    /// Something the user said.
    Send,
    /// The history of a chat the host shows.
    History,
    /// What we missed while we were away.
    CatchUp,
    /// Who is in a channel.
    Who,
    /// How far we have read a private conversation.
    Marker,
    /// What someone says about themselves.
    Profile,
}

/// The most lines [`Pacer::queue_once`] keeps waiting in one lane.
const MAX_WAITING_ONCE: usize = crate::model::MAX_CHANNELS;

/// Who waits to hear that these lines went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ticket {
    /// One part of a message.
    Part { serial: u64, index: usize },
    /// A history request.
    History { serial: u64 },
}

/// Lines that go out together or not at all.
#[derive(Debug)]
pub(super) struct Paced {
    pub(super) lines: Vec<RawMessage>,
    pub(super) ticket: Option<Ticket>,
}

impl From<RawMessage> for Paced {
    fn from(line: RawMessage) -> Self {
        Self {
            lines: alloc::vec![line],
            ticket: None,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Pacer {
    waiting: BTreeMap<(Lane, u64), Paced>,
    next: u64,
    /// When the server will have caught up with everything we sent, by our own estimate.
    caught_up_at_ms: u64,
}

impl Pacer {
    pub(super) fn queue(&mut self, lane: Lane, paced: Paced) {
        self.waiting.insert((lane, self.next), paced);
        self.next += 1;
    }

    /// Queue a line unless the same one waits already. Over the limit the oldest gives way, since
    /// the host asked for the newest last.
    pub(super) fn queue_once(&mut self, lane: Lane, message: RawMessage) {
        let mut waiting = self.waiting.range((lane, 0)..=(lane, u64::MAX));
        if waiting.any(|(_, paced)| paced.lines.first() == Some(&message)) {
            return;
        }
        let mut waiting = self.waiting.range((lane, 0)..=(lane, u64::MAX));
        let oldest = waiting.nth_back(MAX_WAITING_ONCE - 1).map(|(at, _)| *at);
        if let Some(oldest) = oldest {
            self.waiting.remove(&oldest);
        }
        self.queue(lane, message.into());
    }

    /// Count a line of this many bytes that went out. However much we send directly, it only delays
    /// the rest for a while.
    pub(super) fn spend(&mut self, bytes: usize, now_ms: u64) {
        let cost = LINE_MS.saturating_mul(1 + (bytes / BYTES_AT_ONE_COST) as u64);
        self.caught_up_at_ms = self
            .caught_up_at_ms
            .max(now_ms)
            .saturating_add(cost)
            .min(now_ms.saturating_add(2 * BURST_MS));
    }

    /// The next lines the server has room for.
    pub(super) fn pop_due(&mut self, now_ms: u64) -> Option<Paced> {
        if self.caught_up_at_ms.saturating_sub(now_ms) >= BURST_MS {
            return None;
        }
        self.waiting.pop_first().map(|(_, paced)| paced)
    }

    /// When the next waiting lines may go out.
    pub(super) fn next_at(&self) -> Option<u64> {
        (!self.waiting.is_empty()).then(|| self.caught_up_at_ms.saturating_sub(BURST_MS - 1))
    }

    /// Drop what is left of a message that failed, and the line that asks about it.
    pub(super) fn forget_send(&mut self, serial: u64, ping: Option<&RawMessage>) {
        self.waiting.retain(|_, paced| {
            !matches!(paced.ticket, Some(Ticket::Part { serial: of, .. }) if of == serial)
                && paced.lines.first() != ping
        });
    }

    /// Ask for the history of this chat in a request that still waits.
    pub(super) fn rename_history(&mut self, serial: u64, target: &str) {
        let is_it = |paced: &&mut Paced| paced.ticket == Some(Ticket::History { serial });
        let paced = self.waiting.values_mut().find(is_it);
        let line = paced.and_then(|paced| paced.lines.first_mut());
        if let Some(name) = line.and_then(|line| line.params.get_mut(1)) {
            *name = target.into();
        }
    }

    /// Start with a full burst, because registration is not counted against it.
    pub(super) fn refill(&mut self) {
        self.caught_up_at_ms = 0;
    }

    /// Forget everything, because the link it was meant for is gone.
    pub(super) fn clear(&mut self) {
        self.waiting.clear();
        self.refill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Paced {
        RawMessage::new(text, ["x"]).into()
    }

    fn release(pacer: &mut Pacer, now_ms: u64) -> Vec<alloc::string::String> {
        let mut out = Vec::new();
        while let Some(paced) = pacer.pop_due(now_ms) {
            for line in paced.lines {
                pacer.spend(alloc::format!("{line}").len(), now_ms);
                out.push(line.command);
            }
        }
        out
    }

    #[test]
    fn a_long_line_costs_more_than_a_short_one() {
        let mut pacer = Pacer::default();
        for _ in 0..5 {
            let text = "x".repeat(400);
            pacer.queue(Lane::Send, RawMessage::new("PRIVMSG", ["#c", &text]).into());
        }
        assert_eq!(release(&mut pacer, 0).len(), 2);
    }

    #[test]
    fn a_burst_goes_out_at_once_and_the_rest_one_a_second() {
        let mut pacer = Pacer::default();
        for _ in 0..13 {
            pacer.queue(Lane::Send, line("PRIVMSG"));
        }
        assert_eq!(release(&mut pacer, 5_000).len(), 10);
        let next = pacer.next_at().expect("three are waiting");
        assert_eq!(release(&mut pacer, next - 1).len(), 0);
        assert_eq!(release(&mut pacer, next).len(), 1);
        assert_eq!(release(&mut pacer, next + 60_000).len(), 2);
        assert_eq!(pacer.next_at(), None);
    }

    #[test]
    fn what_the_user_said_goes_before_a_member_list() {
        let mut pacer = Pacer::default();
        pacer.queue(Lane::Who, line("WHO"));
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert_eq!(release(&mut pacer, 0), ["PRIVMSG", "WHO"]);
    }

    #[test]
    fn a_long_line_of_profiles_drops_the_oldest() {
        let mut pacer = Pacer::default();
        for n in 0..=MAX_WAITING_ONCE {
            pacer.queue_once(Lane::Profile, RawMessage::new(alloc::format!("{n}"), ["x"]));
            pacer.queue_once(Lane::Profile, RawMessage::new(alloc::format!("{n}"), ["x"]));
        }
        assert_eq!(pacer.waiting.len(), MAX_WAITING_ONCE);
        assert!(release(&mut pacer, 0).starts_with(&["1".into(), "2".into()]));
    }

    #[test]
    fn lines_sent_directly_never_hold_the_queue_back_for_long() {
        let mut pacer = Pacer::default();
        pacer.spend(1_000_000, 0);
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert!(pacer.next_at().is_some_and(|at| at <= BURST_MS + 1));
    }
}
