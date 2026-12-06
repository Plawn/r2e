//! Tests for the shared `reconnect_loop` backoff driver.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use r2e_core::rt::CancelToken;
use r2e_events::backend::reconnect_loop;

#[tokio::test(flavor = "multi_thread")]
async fn no_reconnect_runs_inner_exactly_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let cancel = CancelToken::new();

    let c = calls.clone();
    // reconnect = false → exit after the first attempt, no backoff sleep.
    reconnect_loop(false, Duration::from_secs(30), &cancel, "test", || {
        c.fetch_add(1, Ordering::SeqCst);
        async {}
    })
    .await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn pre_cancelled_token_still_runs_inner_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let cancel = CancelToken::new();
    cancel.cancel();

    let c = calls.clone();
    // Even reconnect = true exits after one attempt when already cancelled.
    reconnect_loop(true, Duration::from_secs(30), &cancel, "test", || {
        c.fetch_add(1, Ordering::SeqCst);
        async {}
    })
    .await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnects_until_cancelled() {
    let calls = Arc::new(AtomicUsize::new(0));
    let cancel = CancelToken::new();

    let c = calls.clone();
    // Cancel on the second attempt: the loop reconnects once (one ~1s backoff),
    // then the post-attempt cancel check breaks it — no third attempt.
    reconnect_loop(true, Duration::from_secs(30), &cancel, "test", || {
        let n = c.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 2 {
            cancel.cancel();
        }
        async {}
    })
    .await;

    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Run `reconnect_loop` on a paused clock and return the virtual-time gaps
/// between consecutive attempts. `block[i]` is how long attempt `i` holds
/// its thread in real time (the healthy-run check reads `std::time::Instant`).
async fn attempt_gaps(max_backoff: Duration, block: &[u64]) -> Vec<Duration> {
    use std::sync::Mutex;

    let starts = Arc::new(Mutex::new(Vec::new()));
    let cancel = CancelToken::new();
    let attempts = block.len();
    let s = starts.clone();
    reconnect_loop(true, max_backoff, &cancel, "test", || {
        let mut starts = s.lock().unwrap();
        starts.push(r2e_core::rt::Instant::now());
        let i = starts.len() - 1;
        if i + 1 == attempts {
            cancel.cancel();
        } else if block[i] > 0 {
            std::thread::sleep(Duration::from_millis(block[i]));
        }
        async {}
    })
    .await;

    let starts = starts.lock().unwrap();
    starts.windows(2).map(|w| w[1] - w[0]).collect()
}

fn assert_gaps(got: &[Duration], want_ms: &[u64]) {
    assert_eq!(got.len(), want_ms.len(), "gaps {got:?}");
    for (g, w) in got.iter().zip(want_ms) {
        let w = Duration::from_millis(*w);
        assert!(
            *g >= w && *g < w + Duration::from_millis(50),
            "gaps {got:?}, want {want_ms:?}"
        );
    }
}

#[r2e_core::test(flavor = "current_thread", start_paused = true)]
async fn backoff_doubles_between_quick_failures() {
    let gaps = attempt_gaps(Duration::from_secs(30), &[0, 0, 0, 0]).await;
    assert_gaps(&gaps, &[1000, 2000, 4000]);
}

#[r2e_core::test(flavor = "current_thread", start_paused = true)]
async fn a_short_run_does_not_reset_the_backoff() {
    // 600 ms is well under `backoff * 4` (8 s): the backoff keeps doubling.
    let gaps = attempt_gaps(Duration::from_secs(30), &[0, 600, 0, 0]).await;
    assert_gaps(&gaps, &[1000, 2000, 4000]);
}

#[r2e_core::test(flavor = "current_thread", start_paused = true)]
async fn a_healthy_run_resets_the_backoff_to_one_second() {
    // max_backoff 100 ms → threshold `backoff * 4` = 400 ms. The 500 ms run
    // counts as healthy: the next wait drops back to 1 s; quick runs don't.
    let gaps = attempt_gaps(Duration::from_millis(100), &[0, 0, 500, 0]).await;
    assert_gaps(&gaps, &[1000, 100, 1000]);
}
