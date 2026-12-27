//! Timers, deadlines, and timeouts.

use std::future::Future;
use std::time::Duration;

// Re-export Instant, Interval and MissedTickBehavior from tokio directly.
//
// Wrapping `tokio::time::Interval` is disproportionate: it has many methods
// (tick, reset, reset_at, set_missed_tick_behavior, …) and callers use
// MissedTickBehavior variants by name. `Instant` is a monotonic timestamp on
// the runtime's own clock — the currency of any deadline-driven timer wheel
// (the scheduler's min-heap), and the only clock `sleep_until` accepts. All
// three are runtime-flavour-neutral; re-exporting them keeps migration
// straightforward if the runtime ever changes.
pub use tokio::time::{Instant, Interval, MissedTickBehavior};

/// Error returned by [`timeout`] when the deadline elapses.
///
/// Wraps `tokio::time::error::Elapsed` privately.
pub struct Elapsed(tokio::time::error::Elapsed);

impl std::fmt::Debug for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Elapsed {}

/// Wait for `duration` to elapse.
///
/// Equivalent to `tokio::time::sleep`.
pub fn sleep(duration: Duration) -> tokio::time::Sleep {
    tokio::time::sleep(duration)
}

/// Run `future`, cancelling it if `duration` elapses first.
///
/// Returns `Ok(output)` or `Err(Elapsed)`.
///
/// Equivalent to `tokio::time::timeout`.
pub async fn timeout<F, T>(duration: Duration, future: F) -> Result<T, Elapsed>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(duration, future)
        .await
        .map_err(Elapsed)
}

/// Wait until `deadline`.
///
/// The deadline form of [`sleep`], on the runtime's own [`Instant`] clock —
/// what a timer wheel driven by absolute fire times needs (the scheduler's
/// min-heap driver).
pub fn sleep_until(deadline: Instant) -> tokio::time::Sleep {
    tokio::time::sleep_until(deadline)
}

/// Create a ticker that fires at a fixed `period`.
///
/// Equivalent to `tokio::time::interval`. Returns `tokio::time::Interval`
/// directly (see crate doc for rationale).
pub fn interval(period: Duration) -> Interval {
    tokio::time::interval(period)
}
