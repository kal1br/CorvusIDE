//! Language-server restart policy kept independent from GPUI for unit tests.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(super) const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
pub(super) const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A server that stayed ready for this long resets the retry counters.
pub(super) const STABLE_AFTER: Duration = Duration::from_secs(30);
/// Sliding window for the restart limit.
pub(super) const RESTART_WINDOW: Duration = Duration::from_secs(60);
/// Maximum failed starts/restarts inside [`RESTART_WINDOW`].
pub(super) const MAX_ATTEMPTS_PER_WINDOW: usize = 5;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Retry { delay: Duration, attempt: u32 },
    GiveUp { message: String },
}

/// Exponential backoff with a per-window attempt limit and a stable-run reset.
#[derive(Debug, Default, Clone)]
pub(super) struct Backoff {
    failures: u32,
    ready_since: Option<Instant>,
    stable: bool,
    recent: VecDeque<Instant>,
    pending: Option<Instant>,
    last_reason: Option<String>,
}

impl Backoff {
    /// Delay before the next attempt: 250 ms, 500 ms, 1 s, ... up to 10 s.
    pub(super) fn delay_for(failures: u32) -> Duration {
        let exponent = failures.saturating_sub(1).min(16);
        let factor = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
        let millis = (INITIAL_BACKOFF.as_millis() as u64).saturating_mul(factor);
        Duration::from_millis(millis).min(MAX_BACKOFF)
    }

    /// Called after a successful `spawn` + `initialize`.
    pub(super) fn on_ready(&mut self, now: Instant) {
        self.ready_since = Some(now);
        self.stable = false;
        self.pending = None;
    }

    /// Reset counters once the server has been ready for [`STABLE_AFTER`].
    /// Returns `true` when the reset happened on this tick.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        if self.stable {
            return false;
        }
        let Some(since) = self.ready_since else {
            return false;
        };
        if now.saturating_duration_since(since) < STABLE_AFTER {
            return false;
        }
        self.stable = true;
        self.failures = 0;
        self.recent.clear();
        self.last_reason = None;
        true
    }

    /// Record a failed launch, initialize or unexpected server exit.
    pub(super) fn on_failure(&mut self, now: Instant, reason: String) -> Failure {
        // A crash after a long healthy run starts a fresh backoff window.
        if let Some(since) = self.ready_since
            && now.saturating_duration_since(since) >= STABLE_AFTER
        {
            self.failures = 0;
            self.recent.clear();
        }
        self.ready_since = None;
        self.stable = false;
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > RESTART_WINDOW)
        {
            self.recent.pop_front();
        }
        self.failures = self.failures.saturating_add(1);
        self.recent.push_back(now);
        self.last_reason = Some(reason.clone());
        if self.recent.len() >= MAX_ATTEMPTS_PER_WINDOW {
            self.pending = None;
            return Failure::GiveUp {
                message: format!("{reason} (попыток за минуту: {})", self.recent.len()),
            };
        }
        let delay = Self::delay_for(self.failures);
        self.pending = Some(now + delay);
        Failure::Retry {
            delay,
            attempt: self.failures + 1,
        }
    }

    /// Mark the scheduler as launched when the pending delay has elapsed.
    /// Repeated calls return `false`, so a watch loop cannot double-start.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if self.pending.is_some_and(|at| now >= at) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(super) fn pending_at(&self) -> Option<Instant> {
        self.pending
    }

    pub(super) fn next_attempt(&self) -> u32 {
        self.failures.saturating_add(1)
    }

    #[cfg(test)]
    pub(super) fn failures(&self) -> u32 {
        self.failures
    }

    pub(super) fn last_reason(&self) -> Option<&str> {
        self.last_reason.as_deref()
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Short human-readable remaining delay for the status bar.
pub(super) fn retry_caption(remaining: Duration) -> String {
    let millis = remaining.as_millis();
    if millis == 0 {
        "сейчас".into()
    } else if millis < 1000 {
        format!("{millis} мс")
    } else {
        format!("{} с", remaining.as_secs_f64().ceil() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_grows_exponentially_and_caps() {
        assert_eq!(Backoff::delay_for(1), Duration::from_millis(250));
        assert_eq!(Backoff::delay_for(2), Duration::from_millis(500));
        assert_eq!(Backoff::delay_for(3), Duration::from_millis(1000));
        assert_eq!(Backoff::delay_for(4), Duration::from_millis(2000));
        assert_eq!(Backoff::delay_for(5), Duration::from_millis(4000));
        assert_eq!(Backoff::delay_for(6), Duration::from_millis(8000));
        assert_eq!(Backoff::delay_for(7), MAX_BACKOFF);
        assert_eq!(Backoff::delay_for(50), MAX_BACKOFF);
    }

    #[test]
    fn stable_run_resets_failures_and_delay() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        match backoff.on_failure(start, "boom".into()) {
            Failure::Retry { delay, attempt } => {
                assert_eq!(delay, Duration::from_millis(250));
                assert_eq!(attempt, 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        backoff.on_ready(start + Duration::from_secs(1));
        assert!(!backoff.tick(start + Duration::from_secs(10)));
        assert_eq!(backoff.failures(), 1);
        assert!(backoff.tick(start + Duration::from_secs(31)));
        assert_eq!(backoff.failures(), 0);
        assert_eq!(backoff.next_attempt(), 1);
        // Subsequent failure starts from the initial delay again.
        match backoff.on_failure(start + Duration::from_secs(40), "again".into()) {
            Failure::Retry { delay, attempt } => {
                assert_eq!(delay, Duration::from_millis(250));
                assert_eq!(attempt, 2);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn crash_after_long_ready_run_also_resets_window() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        for _ in 0..3 {
            let _ = backoff.on_failure(start, "crash".into());
            backoff.on_ready(start + Duration::from_millis(10));
        }
        assert_eq!(backoff.failures(), 3);
        // Even without a tick, a crash after a stable run resets the counters.
        match backoff.on_failure(start + Duration::from_secs(60), "late".into()) {
            Failure::Retry { delay, attempt } => {
                assert_eq!(delay, Duration::from_millis(250));
                assert_eq!(attempt, 2);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn gives_up_after_limit_in_window() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        for index in 1..MAX_ATTEMPTS_PER_WINDOW {
            match backoff.on_failure(start, format!("error {index}")) {
                Failure::Retry { .. } => {}
                other => panic!("unexpected early give up: {other:?}"),
            }
        }
        match backoff.on_failure(start, "last error".into()) {
            Failure::GiveUp { message } => {
                assert!(message.contains("last error"));
                assert!(message.contains(&MAX_ATTEMPTS_PER_WINDOW.to_string()));
            }
            other => panic!("expected give up, got {other:?}"),
        }
        assert_eq!(backoff.pending_at(), None);
    }

    #[test]
    fn failures_expire_outside_the_window() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        for index in 0..MAX_ATTEMPTS_PER_WINDOW - 1 {
            let _ =
                backoff.on_failure(start + Duration::from_secs(index as u64 * 70), "old".into());
        }
        // The earlier failures are outside the 60 s window.
        assert!(matches!(
            backoff.on_failure(start + Duration::from_secs(500), "new".into()),
            Failure::Retry { .. }
        ));
    }

    #[test]
    fn pending_retry_fires_once_without_duplicates() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        match backoff.on_failure(start, "boom".into()) {
            Failure::Retry { delay, .. } => {
                let due = backoff.pending_at().expect("pending");
                assert_eq!(due, start + delay);
                assert!(!backoff.take_due(due - Duration::from_millis(1)));
                assert!(backoff.take_due(due));
                assert!(!backoff.take_due(due));
                assert!(!backoff.take_due(due + Duration::from_secs(1)));
            }
            other => panic!("unexpected {other:?}"),
        }
        // A successful start clears any pending retry.
        let _ = backoff.on_failure(start, "boom".into());
        backoff.on_ready(start + Duration::from_millis(10));
        assert_eq!(backoff.pending_at(), None);
    }

    #[test]
    fn manual_reset_clears_history() {
        let start = Instant::now();
        let mut backoff = Backoff::default();
        let _ = backoff.on_failure(start, "boom".into());
        backoff.reset();
        assert_eq!(backoff.failures(), 0);
        assert_eq!(backoff.pending_at(), None);
        assert_eq!(backoff.last_reason(), None);
    }

    #[test]
    fn formats_remaining_delay() {
        assert_eq!(retry_caption(Duration::from_millis(250)), "250 мс");
        assert_eq!(retry_caption(Duration::from_millis(1000)), "1 с");
        assert_eq!(retry_caption(Duration::from_millis(2100)), "3 с");
        assert_eq!(retry_caption(Duration::ZERO), "сейчас");
    }
}
