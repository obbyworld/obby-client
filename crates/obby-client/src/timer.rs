//! Deadline scheduling, with no clock of its own.
//!
//! Every instant here is a monotonic millisecond count the host measured itself. Nothing in this
//! file reads a clock, so a test drives the whole thing by feeding it numbers.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// A moment in time, as the host's two clocks see it.
///
/// The engine has no clock, so a host reads both and passes them with everything it tells the
/// engine: a new connection, bytes, a command, a tick.
///
/// Monotonic time drives every deadline, because it only ever moves forward; wall clock can jump
/// when a user resets their system clock or NTP steps it. Wall clock stamps a message the server did
/// not stamp itself with `server-time`, and tells us which times of a server cannot be true. This
/// module never reads `unix_ms` at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Now {
    /// Milliseconds on a clock that never goes backward.
    pub monotonic_ms: u64,
    /// Milliseconds since the Unix epoch, or 0 when the host does not know.
    pub unix_ms: u64,
}

/// How long the server is silent before we ask it for a sign of life.
pub(crate) const PING_KEEPALIVE_MS: u64 = 60_000;

/// How long we wait for the answer to a command.
pub(crate) const ANSWER_TIMEOUT_MS: u64 = 30_000;

/// How long the server gets for that sign. It reads our `PING` only after the lines of ours it holds
/// back, which takes up to 40 seconds when we send a lot.
pub(crate) const DEAD_LINK_MS: u64 = 45_000;

/// How long the server gets for one step of a login.
pub(crate) const LOGIN_STEP_MS: u64 = 30_000;

/// How long we wait before we ask for the nick we wanted again. Servers count nick changes.
pub(crate) const RECLAIM_NICK_MS: u64 = 60_000;

/// How long a link the host doubts gets to answer before we call it dead.
pub(crate) const CHECK_LINK_MS: u64 = 4_000;

/// How long a server has to keep us before the next loss starts with a short wait again.
pub(crate) const STEADY_LINK_MS: u64 = 60_000;

/// How long a typing indicator stands before it goes stale.
///
/// The `done` that would clear it can be lost, and a client that waits for one shows someone typing
/// forever, so the indicator expires on its own.
pub(crate) const TYPING_EXPIRY_MS: u64 = 6_000;

/// One named deadline a host can arm and later collect once it falls due.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) enum Deadline {
    /// Time to send the next `PING` to prove the link is still alive.
    PingKeepalive,
    /// No `PONG` answered in time: the link is dead and should be torn down.
    DeadLink,
    /// Give up on a login the server stopped answering.
    Login,
    /// Join our channels without what the server says about itself.
    Enter,
    /// Give up on a list of channels.
    ChannelList,
    /// This connection lasted, so the next loss starts with a short wait.
    SteadyLink,
    /// Time to ask for the nick we wanted again.
    ReclaimNick,
    /// A target's typing indicator expires, keyed by whatever the host uses to identify it (for
    /// instance a channel and nick pair).
    /// Someone composing a message, keyed by where and who.
    ///
    /// Two fields rather than one joined string: any separator we picked could appear in a nick or
    /// a channel, and two different pairs would then share one deadline.
    Typing(String, String),
    /// The call has waited long enough for the media server.
    #[cfg(feature = "voice")]
    Call,
}

/// A set of named deadlines, armed and drained by monotonic time alone.
///
/// A host calls [`Timers::set`] with an absolute instant computed from its own [`Now`], and later
/// calls [`Timers::expire`] with a fresh `Now` to collect whatever fell due since the last drain.
#[derive(Debug, Clone, Default)]
pub(crate) struct Timers {
    deadlines: BTreeMap<Deadline, u64>,
}

impl Timers {
    /// A scheduler with nothing armed.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Arm a deadline for this monotonic instant, replacing any previous one under the same key.
    pub(crate) fn set(&mut self, deadline: Deadline, at_monotonic_ms: u64) {
        self.deadlines.insert(deadline, at_monotonic_ms);
    }

    /// True while a deadline is armed.
    pub(crate) fn is_set(&self, deadline: &Deadline) -> bool {
        self.deadlines.contains_key(deadline)
    }

    /// Disarm a deadline, if one was set.
    pub(crate) fn clear(&mut self, deadline: &Deadline) {
        self.deadlines.remove(deadline);
    }

    /// Every deadline that has fallen due by `now`, earliest first, removed from the schedule so a
    /// second call at the same instant will not return them again.
    pub(crate) fn expire(&mut self, now: Now) -> Vec<Deadline> {
        drain_due(&mut self.deadlines, now.monotonic_ms, |at| *at)
            .into_iter()
            .map(|(deadline, _)| deadline)
            .collect()
    }

    /// The earliest pending deadline, so a host can sleep exactly that long instead of polling.
    pub(crate) fn next(&self) -> Option<u64> {
        self.deadlines.values().min().copied()
    }
}

/// The wait before each reconnect, which doubles up to five minutes.
///
/// A host that wants to avoid a reconnect storm across many clients adds jitter on top.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ReconnectBackoff {
    attempts: u32,
}

impl ReconnectBackoff {
    const BASE_MS: u64 = 2_000;
    const CAP_MS: u64 = 300_000;

    /// The wait before the next attempt.
    pub(crate) fn next_delay_ms(&mut self) -> u64 {
        let factor = 2u64.saturating_pow(self.attempts);
        self.attempts = self.attempts.saturating_add(1);
        Self::BASE_MS.saturating_mul(factor).min(Self::CAP_MS)
    }

    /// Start over, for after a connection that lasted.
    pub(crate) fn reset(&mut self) {
        self.attempts = 0;
    }
}

/// Remove every entry whose deadline has passed, earliest first.
///
/// Deadlines are the value in the map rather than the key, so the map's own ordering is by whatever
/// names the entry and says nothing about when it falls due. Both the timer wheel and the joins we
/// wait for need the same drain, and having it once is what keeps "due" meaning one thing.
pub(crate) fn drain_due<K, V>(
    map: &mut alloc::collections::BTreeMap<K, V>,
    now_ms: u64,
    deadline_of: impl Fn(&V) -> u64,
) -> Vec<(K, V)>
where
    K: Ord + Clone,
{
    let mut due: Vec<(u64, K)> = map
        .iter()
        .filter(|(_, value)| deadline_of(value) <= now_ms)
        .map(|(key, value)| (deadline_of(value), key.clone()))
        .collect();
    due.sort_by_key(|(at, _)| *at);
    due.into_iter()
        .filter_map(|(_, key)| map.remove(&key).map(|value| (key, value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    fn now(monotonic_ms: u64) -> Now {
        Now {
            monotonic_ms,
            unix_ms: 0,
        }
    }

    #[test]
    fn a_deadline_fires_exactly_at_its_instant_and_not_before() {
        let mut timers = Timers::new();
        timers.set(Deadline::PingKeepalive, 1_000);
        assert_eq!(timers.expire(now(999)), [] as [Deadline; 0]);
        assert_eq!(timers.expire(now(1_000)), vec![Deadline::PingKeepalive]);
    }

    #[test]
    fn several_deadlines_expire_in_one_call_in_order() {
        let mut timers = Timers::new();
        timers.set(Deadline::DeadLink, 300);
        timers.set(Deadline::PingKeepalive, 100);
        timers.set(Deadline::ReclaimNick, 200);
        let due = timers.expire(now(1_000));
        assert_eq!(
            due,
            vec![
                Deadline::PingKeepalive,
                Deadline::ReclaimNick,
                Deadline::DeadLink
            ]
        );
    }

    #[test]
    fn expiring_drains_a_deadline_so_it_does_not_fire_twice() {
        let mut timers = Timers::new();
        timers.set(Deadline::DeadLink, 100);
        assert_eq!(timers.expire(now(200)), vec![Deadline::DeadLink]);
        assert_eq!(timers.expire(now(200)), [] as [Deadline; 0]);
    }

    #[test]
    fn next_returns_the_earliest_pending_deadline() {
        let mut timers = Timers::new();
        assert_eq!(timers.next(), None);
        timers.set(Deadline::DeadLink, 500);
        timers.set(Deadline::PingKeepalive, 200);
        assert_eq!(timers.next(), Some(200));
    }

    #[test]
    fn clearing_a_deadline_disarms_it() {
        let mut timers = Timers::new();
        timers.set(Deadline::PingKeepalive, 100);
        timers.clear(&Deadline::PingKeepalive);
        assert_eq!(timers.expire(now(1_000)), [] as [Deadline; 0]);
        assert_eq!(timers.next(), None);
    }

    #[test]
    fn per_key_typing_deadlines_are_independent() {
        let mut timers = Timers::new();
        timers.set(Deadline::Typing("#a".to_string(), "alice".to_string()), 100);
        timers.set(Deadline::Typing("#a".to_string(), "bob".to_string()), 200);
        assert_eq!(
            timers.expire(now(100)),
            vec![Deadline::Typing("#a".to_string(), "alice".to_string())]
        );
        assert_eq!(timers.next(), Some(200));
    }

    #[test]
    fn the_wait_doubles_up_to_five_minutes_and_starts_over() {
        let mut backoff = ReconnectBackoff::default();
        let waits: Vec<u64> = (0..100).map(|_| backoff.next_delay_ms()).collect();
        assert_eq!(waits[..3], [2_000, 4_000, 8_000]);
        assert_eq!(waits[8..], [300_000; 92]);
        backoff.reset();
        assert_eq!(backoff.next_delay_ms(), 2_000);
    }
}
