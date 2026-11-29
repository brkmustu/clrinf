use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Time source abstraction for deterministic expiration, replay protection, and token validation.
pub trait Clock: Send + Sync + 'static {
    /// Current Unix timestamp in milliseconds.
    fn now_ms(&self) -> i64;

    /// Current Unix timestamp in whole seconds (floor division toward negative infinity).
    fn now_secs(&self) -> i64 {
        self.now_ms().div_euclid(1000)
    }
}

/// Default wall-clock implementation backed by [`SystemTime::now()`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}

/// Deterministic in-memory [`Clock`] for unit and integration tests (zero sleeping required).
#[derive(Debug)]
pub struct ManualClock {
    now_ms: AtomicI64,
}

impl ManualClock {
    pub fn new(now_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(now_ms),
        }
    }

    pub fn from_secs(now_secs: i64) -> Self {
        Self::new(now_secs.saturating_mul(1000))
    }

    pub fn set_ms(&self, now_ms: i64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    pub fn set_secs(&self, now_secs: i64) {
        self.set_ms(now_secs.saturating_mul(1000));
    }

    pub fn advance_ms(&self, delta_ms: i64) -> i64 {
        self.now_ms
            .fetch_add(delta_ms, Ordering::SeqCst)
            .saturating_add(delta_ms)
    }

    pub fn advance_secs(&self, delta_secs: i64) -> i64 {
        self.advance_ms(delta_secs.saturating_mul(1000))
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_tracks_milliseconds_and_seconds_deterministically() {
        let clock = ManualClock::from_secs(100);
        assert_eq!(clock.now_secs(), 100);
        assert_eq!(clock.now_ms(), 100_000);

        clock.advance_ms(1_500);
        assert_eq!(clock.now_ms(), 101_500);
        assert_eq!(clock.now_secs(), 101);

        clock.advance_secs(59);
        assert_eq!(clock.now_secs(), 160);
    }
}
