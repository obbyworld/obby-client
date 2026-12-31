//! Holding back what would arrive faster than a server takes it.
//!
//! A server lets a client send a burst and then about one command a second, and it disconnects one
//! that keeps going. Everything that can come in bulk waits here, the most urgent first.

use alloc::collections::{BTreeMap, btree_map};
use alloc::vec::Vec;
use obby_proto::RawMessage;

/// What one line costs, and how much we may spend ahead of the clock.
const LINE_MS: u64 = 1_000;
const BURST_MS: u64 = 10_000;

/// How much of the burst we leave for what the user does next, while we ask for things ourselves.
const KEPT_FREE_MS: u64 = 3_000;

/// How far ahead a command may be that does not wait behind others, so that a kick goes out in the
/// middle of a long text.
const DIRECT_MS: u64 = 15_000;

/// A line costs the same again for every so many bytes, the way `UnrealIRCd` counts them.
const BYTES_AT_ONE_COST: usize = 90;

/// The least an admin of `ObbyIRCd` is offered for that. We count this way where no answer tells us
/// how far the server got.
const LEAST_BYTES_AT_ONE_COST: usize = 50;

/// How many bytes of what the user said may be without an answer. A server that reads slower than we
/// think keeps them in a queue, and the smallest queue is 4,096 bytes, in `InspIRCd`.
const MAX_UNANSWERED_BYTES: usize = 2_000;

/// Which queue a line waits in. The first one here goes out first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Lane {
    /// Something the user said.
    Send,
    /// The history of a chat the host shows.
    History,
    /// Everything else the host asks for, once there is more of it than the server takes at once.
    Command,
    /// What we missed while we were away.
    CatchUp,
    /// How far we have read a private conversation.
    Marker,
    /// What we ask for ourselves when the server says that something changed.
    Own,
    /// Who is in a channel.
    Who,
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
    /// The server answers these lines, which tells us how far it got.
    pub(super) is_answered: bool,
}

impl Paced {
    fn bytes(&self) -> usize {
        let bytes = |line: &RawMessage| alloc::format!("{line}").len();
        self.lines.iter().map(bytes).sum()
    }
}

impl From<RawMessage> for Paced {
    fn from(line: RawMessage) -> Self {
        Self {
            lines: alloc::vec![line],
            ticket: None,
            is_answered: false,
        }
    }
}

/// A time counted in what our lines cost the server.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Cost {
    all_ms: u64,
    /// The same when lines the server answers count as short ones.
    lines_ms: u64,
}

#[derive(Debug, Default)]
pub(super) struct Pacer {
    waiting: BTreeMap<(Lane, u64), Paced>,
    next: u64,
    /// When the server will have caught up with everything we sent, by our own estimate.
    caught_up_at: Cost,
    /// What everything we sent so far cost.
    spent: Cost,
    /// True after a line of the user, so that neither they nor a long row of commands waits for the
    /// end of the other.
    is_command_next: bool,
}

impl Pacer {
    pub(super) fn queue(&mut self, lane: Lane, paced: Paced) {
        self.waiting.insert((lane, self.next), paced);
        self.next += 1;
    }

    /// Queue a line unless the same one waits already. Over the limit the oldest gives way, since
    /// the host asked for the newest last.
    pub(super) fn queue_once(&mut self, lane: Lane, message: RawMessage) {
        let mut waiting = self.waiting_in(lane);
        if waiting.any(|(_, paced)| paced.lines.first() == Some(&message)) {
            return;
        }
        let mut waiting = self.waiting_in(lane);
        let oldest = waiting.nth_back(MAX_WAITING_ONCE - 1).map(|(at, _)| *at);
        if let Some(oldest) = oldest {
            self.waiting.remove(&oldest);
        }
        self.queue(lane, message.into());
    }

    /// Count a line of this many bytes that went out. However much we send directly, it only delays
    /// the rest for a while.
    pub(super) fn spend(
        &mut self,
        line: &RawMessage,
        bytes: usize,
        is_answered: bool,
        now_ms: u64,
    ) {
        // `InspIRCd` counts a JOIN like two other lines
        let least = if line.is("JOIN") { 2 } else { 1 };
        let lines = least + (bytes / BYTES_AT_ONE_COST) as u64;
        let after = |at_ms: u64, lines: u64| {
            at_ms
                .max(now_ms)
                .saturating_add(LINE_MS.saturating_mul(lines))
                .min(now_ms.saturating_add(2 * BURST_MS))
        };
        self.caught_up_at.all_ms = after(self.caught_up_at.all_ms, lines);
        self.spent.all_ms += LINE_MS * lines;
        let lines = if is_answered {
            least
        } else {
            least + (bytes / LEAST_BYTES_AT_ONE_COST) as u64
        };
        self.caught_up_at.lines_ms = after(self.caught_up_at.lines_ms, lines);
        self.spent.lines_ms += LINE_MS * lines;
    }

    pub(super) const fn spent(&self) -> Cost {
        self.spent
    }

    /// The server answered the last line of what had cost this much. It reads on only while it is
    /// less than a burst behind, so that and what we sent since is all it can have left.
    pub(super) fn answered(&mut self, then: Cost, now_ms: u64) {
        let at_most = |spent_ms: u64, then_ms| now_ms + BURST_MS + spent_ms.saturating_sub(then_ms);
        let at = &mut self.caught_up_at;
        at.all_ms = at.all_ms.min(at_most(self.spent.all_ms, then.all_ms));
        at.lines_ms = at.lines_ms.min(at_most(self.spent.lines_ms, then.lines_ms));
    }

    /// Take the next lines, once [`Pacer::next_at`] has come.
    pub(super) fn pop(&mut self) -> Option<Paced> {
        let (&at, _) = self.head()?;
        self.is_command_next = at.0 < Lane::Command;
        self.waiting.remove(&at)
    }

    pub(super) fn next_lane(&self) -> Option<Lane> {
        self.head().map(|(at, _)| at.0)
    }

    /// When the server has room for the next lines, when this much of what we said has no answer
    /// yet. `None` while they wait for one.
    pub(super) fn next_at(&self, unanswered: usize) -> Option<u64> {
        let (at, paced) = self.head()?;
        let caught_up_at_ms = if at.0 == Lane::Command {
            self.commands_caught_up_at_ms(unanswered)
        } else if unanswered > 0 && unanswered + paced.bytes() > MAX_UNANSWERED_BYTES {
            return None;
        } else if paced.is_answered {
            self.caught_up_at.lines_ms
        } else {
            self.caught_up_at.all_ms
        };
        let kept_free_ms = if at.0 > Lane::Command {
            KEPT_FREE_MS
        } else {
            0
        };
        Some(caught_up_at_ms.saturating_sub(BURST_MS - kept_free_ms - 1))
    }

    fn head(&self) -> Option<(&(Lane, u64), &Paced)> {
        let mut commands = self.waiting_in(Lane::Command);
        let command = commands.next().filter(|_| self.is_command_next);
        command.or_else(|| self.waiting.first_key_value())
    }

    fn waiting_in(&self, lane: Lane) -> btree_map::Range<'_, (Lane, u64), Paced> {
        self.waiting.range((lane, 0)..=(lane, u64::MAX))
    }

    /// A server that answered everything we said is done with it, however long it was.
    fn commands_caught_up_at_ms(&self, unanswered: usize) -> u64 {
        if unanswered == 0 {
            self.caught_up_at.lines_ms
        } else {
            self.caught_up_at.all_ms.max(self.caught_up_at.lines_ms)
        }
    }

    /// True when the server has room for a command, and no other waits.
    pub(super) fn takes_command(&self, unanswered: usize, now_ms: u64) -> bool {
        let caught_up_at_ms = self.commands_caught_up_at_ms(unanswered);
        self.waiting_in(Lane::Command).next().is_none()
            && caught_up_at_ms < now_ms.saturating_add(DIRECT_MS)
    }

    /// True while we did not ask yet how far we have read some conversation.
    pub(super) fn is_asking_markers(&self) -> bool {
        self.waiting_in(Lane::Marker).next().is_some()
    }

    /// True while a line for this chat waits among what the user said.
    pub(super) fn is_sending(&self, is_it: impl Fn(&str) -> bool) -> bool {
        let lines = self
            .waiting_in(Lane::Send)
            .flat_map(|(_, paced)| &paced.lines);
        lines.filter_map(|line| line.param(0)).any(is_it)
    }

    /// Put the `JOIN` of a channel in front of what we have to say there, when it still waits, and
    /// behind the `PART` it follows.
    pub(super) fn join_first(&mut self, is_it: impl Fn(&str) -> bool) {
        let is_ours = |paced: &Paced| {
            let line = paced.lines.first();
            let line = line.filter(|line| line.is("JOIN") || line.is("PART"));
            let channels = line.and_then(|line| line.param(0));
            channels.is_some_and(|channels| channels.split(',').any(&is_it))
        };
        let commands = self.waiting_in(Lane::Command);
        let ours: Vec<_> = commands
            .filter(|(_, paced)| is_ours(paced))
            .map(|(at, _)| *at)
            .collect();
        for at in ours {
            if let Some(line) = self.waiting.remove(&at) {
                self.queue(Lane::Send, line);
            }
        }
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
        self.caught_up_at = Cost::default();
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
        while pacer.next_at(0).is_some_and(|at| at <= now_ms)
            && let Some(paced) = pacer.pop()
        {
            for line in paced.lines {
                let bytes = alloc::format!("{line}").len();
                pacer.spend(&line, bytes, paced.is_answered, now_ms);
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
        let next = pacer.next_at(0).expect("three are waiting");
        assert_eq!(release(&mut pacer, next - 1).len(), 0);
        assert_eq!(release(&mut pacer, next).len(), 1);
        assert_eq!(release(&mut pacer, next + 60_000).len(), 2);
        assert_eq!(pacer.next_at(0), None);
    }

    #[test]
    fn what_the_user_said_goes_before_a_member_list() {
        let mut pacer = Pacer::default();
        pacer.queue(Lane::Who, line("WHO"));
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert_eq!(release(&mut pacer, 0), ["PRIVMSG", "WHO"]);
    }

    #[test]
    fn how_far_we_read_goes_before_who_is_in_a_channel() {
        let mut pacer = Pacer::default();
        for (lane, command) in [
            (Lane::Who, "WHO"),
            (Lane::Own, "NAMES"),
            (Lane::Marker, "MARKREAD"),
            (Lane::CatchUp, "CHATHISTORY"),
        ] {
            pacer.queue(lane, line(command));
        }
        let order = ["CHATHISTORY", "MARKREAD", "NAMES", "WHO"];
        assert_eq!(release(&mut pacer, 0), order);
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
    fn a_message_and_a_long_row_of_commands_take_turns() {
        let mut pacer = Pacer::default();
        for command in ["JOIN", "PART", "KICK"] {
            pacer.queue(Lane::Command, line(command));
        }
        pacer.queue(Lane::Send, line("PRIVMSG"));
        pacer.queue(Lane::Send, line("NOTICE"));
        let order = ["PRIVMSG", "JOIN", "NOTICE", "PART", "KICK"];
        assert_eq!(release(&mut pacer, 0), order);
    }

    #[test]
    fn a_join_that_waits_goes_before_what_we_say_there() {
        let mut pacer = Pacer::default();
        for channel in ["#a", "#b"] {
            let join = RawMessage::new("JOIN", [channel]);
            pacer.queue(Lane::Command, join.into());
        }
        pacer.join_first(|channel| channel == "#b");
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert_eq!(release(&mut pacer, 0), ["JOIN", "JOIN", "PRIVMSG"]);
        assert!(pacer.takes_command(0, 0));
    }

    #[test]
    fn a_part_that_waits_stays_in_front_of_its_join() {
        let mut pacer = Pacer::default();
        for command in ["PART", "JOIN"] {
            pacer.queue(Lane::Command, RawMessage::new(command, ["#a"]).into());
        }
        pacer.join_first(|channel| channel == "#a");
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert_eq!(release(&mut pacer, 0), ["PART", "JOIN", "PRIVMSG"]);
    }

    #[test]
    fn an_answer_says_that_the_server_is_a_burst_behind_at_most() {
        let mut pacer = Pacer::default();
        let mut asked = Vec::new();
        for _ in 0..16 {
            pacer.spend(&RawMessage::new("CHATHISTORY", ["x"]), 1, false, 0);
            asked.push(pacer.spent());
        }
        pacer.queue(Lane::Send, line("PRIVMSG"));
        pacer.answered(asked[13], 0);
        assert_eq!(pacer.next_at(0), Some(2_001));
        pacer.answered(asked[14], 0);
        assert_eq!(pacer.next_at(0), Some(1_001));
        pacer.answered(asked[14], 0);
        assert_eq!(pacer.next_at(0), Some(1_001));
        pacer.answered(asked[0], 0);
        assert_eq!(pacer.next_at(0), Some(1_001));
    }

    #[test]
    fn lines_sent_directly_never_hold_the_queue_back_for_long() {
        let mut pacer = Pacer::default();
        pacer.spend(&RawMessage::new("PRIVMSG", ["x"]), 1_000_000, false, 0);
        pacer.queue(Lane::Send, line("PRIVMSG"));
        assert!(pacer.next_at(0).is_some_and(|at| at <= BURST_MS + 1));
    }
}
