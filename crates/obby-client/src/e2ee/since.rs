//! Waits that start when the clock is right.

/// When something happened.
///
/// The engine learns the time from the host's ticks, so the time it holds in between can be half a
/// minute old. A wait therefore starts at the tick that follows, and until then it is due at once.
#[derive(Clone, Copy, Default)]
pub(super) struct Since(Option<u64>);

impl Since {
    /// Whether `wait_ms` have passed at this tick.
    pub(super) fn is_over(&mut self, wait_ms: u64, now_ms: u64) -> bool {
        now_ms.saturating_sub(*self.0.get_or_insert(now_ms)) >= wait_ms
    }

    /// When the host has to tick for this wait.
    pub(super) fn due_ms(self, wait_ms: u64) -> u64 {
        self.0
            .map_or(0, |since_ms| since_ms.saturating_add(wait_ms))
    }
}
