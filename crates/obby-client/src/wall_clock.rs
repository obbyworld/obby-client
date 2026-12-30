//! What time it is, going by the host and by the lines the server stamps.

/// How far ahead of ours a server's clock may run.
pub(crate) const CLOCK_SKEW_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WallClock {
    /// What the host told us last, or 0 when it does not know.
    host_ms: u64,
    latest_ms: u64,
}

impl WallClock {
    /// The latest moment the host or the server named, which stamps a line that has no time.
    pub(crate) fn latest_ms(&self) -> u64 {
        self.latest_ms
    }

    /// The last moment something can have happened at. A later one is a mistake.
    pub(crate) fn horizon_ms(&self) -> u64 {
        match self.host_ms {
            0 => u64::MAX,
            host_ms => host_ms.saturating_add(CLOCK_SKEW_MS),
        }
    }

    /// Follow the clock of the host, back as well when we are too far ahead of it.
    pub(crate) fn set(&mut self, host_ms: u64) {
        self.host_ms = host_ms;
        if self.latest_ms < host_ms || self.latest_ms > self.horizon_ms() {
            self.latest_ms = host_ms;
        }
    }

    /// Note a moment something happened at.
    pub(crate) fn saw(&mut self, at_ms: u64) {
        if at_ms <= self.horizon_ms() {
            self.latest_ms = self.latest_ms.max(at_ms);
        }
    }
}
