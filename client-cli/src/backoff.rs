//! Exponential backoff for polling loops.
//!
//! Backoff starts at [`INITIAL_SECS`], doubles after each empty poll, and is
//! capped at [`MAX_SECS`].  A non-empty result resets it to [`INITIAL_SECS`].
//!
//! # Example
//!
//! ```rust,ignore
//! let mut backoff = Backoff::new();
//! loop {
//!     match poll().await {
//!         Ok(items) if items.is_empty() => backoff.record_empty(),
//!         Ok(_) => backoff.record_non_empty(),
//!         Err(_) => { /* handle error */ }
//!     }
//!     tokio::time::sleep(backoff.delay()).await;
//! }
//! ```

use std::time::Duration;

use crate::defaults::RATE_LIMIT_DEFAULT_WAIT_SECS;

/// Initial polling interval, in seconds.
const INITIAL_SECS: u64 = 1;
/// Maximum polling interval, in seconds.
const MAX_SECS: u64 = 30;

/// Tracks the current backoff delay for a polling loop.
///
/// Call [`record_empty`][Backoff::record_empty] after a poll that returned no
/// useful data to double the delay (up to [`MAX_SECS`]).  Call
/// [`record_non_empty`][Backoff::record_non_empty] when data is found to reset
/// the delay to [`INITIAL_SECS`].  Read the current delay with
/// [`delay`][Backoff::delay] to obtain the `Duration` to sleep.
#[derive(Debug, Clone)]
pub struct Backoff {
    current: Duration,
}

impl Backoff {
    /// Create a new `Backoff` with the initial delay.
    pub fn new() -> Self {
        Self { current: Duration::from_secs(INITIAL_SECS) }
    }

    /// Create a new `Backoff` with a caller-specified initial delay.
    ///
    /// The initial delay is capped at [`MAX_SECS`] so all subsequent
    /// exponential growth stays within the documented bound.
    pub fn with_initial_delay(initial_secs: u64) -> Self {
        Self { current: Duration::from_secs(initial_secs.clamp(1, MAX_SECS)) }
    }

    /// Record an empty poll result: doubles the delay, capped at `MAX_SECS`.
    pub fn record_empty(&mut self) {
        let doubled = self.current.as_secs().saturating_mul(2);
        self.current = Duration::from_secs(doubled.min(MAX_SECS));
    }

    /// Record a non-empty poll result: resets the delay to `INITIAL_SECS`.
    pub fn record_non_empty(&mut self) {
        self.current = Duration::from_secs(INITIAL_SECS);
    }

    /// Return the current delay to sleep before the next poll.
    pub fn delay(&self) -> Duration {
        self.current
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

/// 计算一次限流重试应睡眠的时长，并压到调用方剩余预算以内。
///
/// 服务端 `Retry-After` 给出的是一个完整限流窗口（默认 60 秒），可能远超
/// `--wait-timeout` 之类的调用方期限。若不裁剪，调用方会在自身期限已过后
/// 继续睡眠，最终只能被外层子进程超时杀掉，而不是按契约返回超时错误。
///
/// # 参数
/// * `retry_after_secs` — 服务端 `Retry-After`，缺失时使用默认等待值。
/// * `remaining` — 调用方距离自身期限还剩的时间。
pub fn clamp_rate_limit_wait(retry_after_secs: Option<u64>, remaining: Duration) -> Duration {
    let server_wait = Duration::from_secs(retry_after_secs.unwrap_or(RATE_LIMIT_DEFAULT_WAIT_SECS));
    server_wait.min(remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_delay_is_one_second() {
        let b = Backoff::new();
        assert_eq!(b.delay(), Duration::from_secs(1));
    }

    #[test]
    fn record_empty_doubles_delay() {
        let mut b = Backoff::new();
        b.record_empty();
        assert_eq!(b.delay(), Duration::from_secs(2));
        b.record_empty();
        assert_eq!(b.delay(), Duration::from_secs(4));
    }

    #[test]
    fn record_empty_caps_at_max_secs() {
        let mut b = Backoff::new();
        // Exhaust the cap quickly.
        for _ in 0..10 {
            b.record_empty();
        }
        assert_eq!(b.delay(), Duration::from_secs(MAX_SECS));
        // Additional empties must not exceed the cap.
        b.record_empty();
        assert_eq!(b.delay(), Duration::from_secs(MAX_SECS));
    }

    #[test]
    fn record_non_empty_resets_to_initial() {
        let mut b = Backoff::new();
        b.record_empty();
        b.record_empty();
        assert_eq!(b.delay(), Duration::from_secs(4));
        b.record_non_empty();
        assert_eq!(b.delay(), Duration::from_secs(INITIAL_SECS));
    }

    #[test]
    fn delay_sequence_matches_expected_powers_of_two() {
        // Sequence: initial=1, then doubles each empty, capped at MAX_SECS=30.
        // Index i is the delay *after* i calls to record_empty.
        let expected: &[u64] = &[1, 2, 4, 8, 16, 30, 30];
        let mut b = Backoff::new();
        assert_eq!(b.delay().as_secs(), expected[0]);
        for &exp in &expected[1..] {
            b.record_empty();
            assert_eq!(b.delay().as_secs(), exp);
        }
    }

    #[test]
    fn default_produces_same_initial_as_new() {
        assert_eq!(Backoff::default().delay(), Backoff::new().delay());
    }

    #[test]
    fn with_initial_delay_uses_requested_delay_within_cap() {
        assert_eq!(Backoff::with_initial_delay(5).delay(), Duration::from_secs(5));
    }

    #[test]
    fn clamp_rate_limit_wait_uses_server_value_when_budget_is_larger() {
        assert_eq!(
            clamp_rate_limit_wait(Some(60), Duration::from_secs(120)),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn clamp_rate_limit_wait_never_exceeds_remaining_budget() {
        assert_eq!(clamp_rate_limit_wait(Some(60), Duration::from_secs(7)), Duration::from_secs(7));
    }

    #[test]
    fn clamp_rate_limit_wait_falls_back_to_default_when_header_missing() {
        assert_eq!(
            clamp_rate_limit_wait(None, Duration::from_secs(120)),
            Duration::from_secs(RATE_LIMIT_DEFAULT_WAIT_SECS)
        );
    }

    #[test]
    fn clamp_rate_limit_wait_returns_zero_for_exhausted_budget() {
        assert_eq!(clamp_rate_limit_wait(Some(60), Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn with_initial_delay_clamps_to_supported_range() {
        assert_eq!(Backoff::with_initial_delay(0).delay(), Duration::from_secs(1));
        assert_eq!(Backoff::with_initial_delay(99).delay(), Duration::from_secs(MAX_SECS));
    }
}
