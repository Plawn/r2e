use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use r2e_executor::{ExecutorConfig, PoolExecutor, RejectedError};
use tokio::sync::Notify;

#[tokio::test]
async fn submit_and_await_returns_result() {
    let exec = PoolExecutor::new(ExecutorConfig::default());
    let handle = exec.submit(async { 7 + 35 }).expect("submit ok");
    let result = handle.await.expect("job should succeed");
    assert_eq!(result, 42);

    let m = exec.metrics();
    assert_eq!(m.completed, 1);
    assert_eq!(m.queued, 0);
    assert_eq!(m.running, 0);
    assert_eq!(m.rejected, 0);
}

#[tokio::test]
async fn concurrent_limit_enforced_by_semaphore() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 2,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });

    let inflight = Arc::new(AtomicU32::new(0));
    let max_seen = Arc::new(AtomicU32::new(0));
    let release = Arc::new(Notify::new());

    let mut handles = Vec::new();
    for _ in 0..3 {
        let inflight = inflight.clone();
        let max_seen = max_seen.clone();
        let release = release.clone();
        handles.push(
            exec.submit(async move {
                let cur = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(cur, Ordering::SeqCst);
                release.notified().await;
                inflight.fetch_sub(1, Ordering::SeqCst);
            })
            .expect("submit ok"),
        );
    }

    // Let pending jobs reach steady state.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(exec.metrics().running, 2);
    assert_eq!(exec.metrics().queued, 1);

    // Release all 3 jobs.
    release.notify_waiters();
    // Notify once more after first two finish so third (now running) wakes too.
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.notify_waiters();

    for h in handles {
        h.await.expect("job should succeed");
    }
    assert_eq!(
        max_seen.load(Ordering::SeqCst),
        2,
        "only 2 jobs may run at once"
    );
}

#[tokio::test]
async fn try_submit_rejects_when_queue_full() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 1,
        queue_capacity: 1,
        shutdown_timeout: Duration::from_secs(5),
    });
    let release = Arc::new(Notify::new());

    // Slot 1: running.
    let r1 = release.clone();
    let h1 = exec
        .try_submit(async move { r1.notified().await })
        .expect("first slot ok");
    // Slot 2: queued.
    let r2 = release.clone();
    let h2 = exec
        .try_submit(async move { r2.notified().await })
        .expect("second slot ok");

    tokio::time::sleep(Duration::from_millis(30)).await;

    // Third must be rejected — cap is max_concurrent + queue_capacity = 2.
    let err = exec
        .try_submit(async {})
        .err()
        .expect("third should be rejected");
    assert_eq!(err, RejectedError::QueueFull);
    assert!(exec.metrics().rejected >= 1);

    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.notify_waiters();
    h1.await.unwrap();
    h2.await.unwrap();
}

#[tokio::test]
async fn graceful_shutdown_drains_running_jobs() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 4,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });

    let counter = Arc::new(AtomicU32::new(0));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let c = counter.clone();
        handles.push(
            exec.submit(async move {
                tokio::time::sleep(Duration::from_millis(80)).await;
                c.fetch_add(1, Ordering::SeqCst);
            })
            .expect("submit ok"),
        );
    }

    // Let all 4 jobs acquire their permits and start running.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(exec.metrics().running, 4);

    let drained = exec.shutdown_graceful(Duration::from_secs(2)).await;
    assert!(drained, "graceful shutdown should drain within timeout");
    assert!(exec.is_shut_down());

    for h in handles {
        h.await.expect("running jobs finish despite shutdown");
    }
    assert_eq!(counter.load(Ordering::SeqCst), 4);

    // New submissions after shutdown are rejected.
    let post = exec.submit(async { 1 });
    assert_eq!(post.err(), Some(RejectedError::Shutdown));
    let try_post = exec.try_submit(async { 1 });
    assert_eq!(try_post.err(), Some(RejectedError::Shutdown));
}

#[tokio::test]
async fn shutdown_aborts_queued_submissions() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 1,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });
    let release = Arc::new(Notify::new());

    let r = release.clone();
    let running = exec
        .submit(async move {
            r.notified().await;
            "done"
        })
        .expect("submit ok");
    // Queued — never gets a permit because we shut down before releasing.
    let queued = exec.submit(async { "never" }).expect("submit ok");

    tokio::time::sleep(Duration::from_millis(20)).await;
    exec.shutdown();

    assert_eq!(exec.try_submit(async { "late" }).err(), Some(RejectedError::Shutdown));

    // Queued task panics with shutdown message — JoinError::is_panic() is true.
    // Bounded: a shutdown that fails to abandon the queue must fail, not hang.
    let queued_result = tokio::time::timeout(Duration::from_secs(2), queued)
        .await
        .expect("a queued job must be abandoned on shutdown, not left waiting");
    assert!(queued_result.is_err());
    assert!(queued_result.unwrap_err().is_panic());

    // Allow the running task to finish.
    release.notify_waiters();
    assert_eq!(running.await.unwrap(), "done");
}

// ── #1066: an aborted job must not leak its counters ─────────────────────
//
// `JobHandle::abort` drops the job future at its next await point, so any
// bookkeeping written *after* `fut.await` never runs. Before the RAII guards,
// a single aborted running job pinned `drain_count` above zero forever, and
// every `shutdown_graceful` after it sat out the full timeout on an idle pool.

#[tokio::test]
async fn aborting_a_running_job_releases_its_drain_slot() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 1,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });

    let h = exec
        .submit(async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        })
        .expect("submit ok");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(exec.metrics().running, 1, "the job holds the only permit");

    h.abort();
    assert!(
        h.await.expect_err("aborted").is_cancelled(),
        "the handle resolves to a cancelled JoinError"
    );

    let m = exec.metrics();
    assert_eq!(m.running, 0, "the permit must be back");
    assert_eq!(m.completed, 1, "an aborted job still counts as completed");

    let start = std::time::Instant::now();
    let drained = exec.shutdown_graceful(Duration::from_secs(1)).await;
    assert!(
        drained,
        "an idle pool must drain immediately after an abort"
    );
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "drain must be prompt, not a timeout expiry: {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn aborting_a_queued_job_releases_its_queue_slot() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 1,
        queue_capacity: 1,
        shutdown_timeout: Duration::from_secs(5),
    });
    let release = Arc::new(Notify::new());

    let r = release.clone();
    let running = exec
        .submit(async move {
            r.notified().await;
        })
        .expect("submit ok");
    tokio::time::sleep(Duration::from_millis(10)).await;

    // Waits for the permit `running` holds.
    let queued = exec.submit(async {}).expect("submit ok");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(exec.metrics().queued, 1);
    // The queue is full: cap = 1 running + 1 queued.
    assert_eq!(
        exec.try_submit(async {}).err(),
        Some(RejectedError::QueueFull)
    );

    queued.abort();
    assert!(queued.await.expect_err("aborted").is_cancelled());

    assert_eq!(
        exec.metrics().queued,
        0,
        "an aborted queued job must give its slot back"
    );
    // ...and `try_submit` sees the freed slot again.
    let refilled = exec.try_submit(async {}).expect("slot freed by the abort");

    release.notify_waiters();
    running.await.unwrap();
    refilled.await.unwrap();
}

#[tokio::test]
async fn shutdown_while_a_detached_job_is_queued_releases_its_queue_slot() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 1,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });
    let release = Arc::new(Notify::new());

    let r = release.clone();
    let running = exec
        .submit(async move {
            r.notified().await;
        })
        .expect("submit ok");
    tokio::time::sleep(Duration::from_millis(10)).await;

    let ran = Arc::new(AtomicU32::new(0));
    let flag = ran.clone();
    exec.submit_detached(async move {
        flag.fetch_add(1, Ordering::SeqCst);
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(exec.metrics().queued, 1);

    // Shutdown drops the queued detached job before it ever runs.
    exec.shutdown();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        exec.metrics().queued,
        0,
        "the dropped queued job gave its slot back"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "it never ran");

    // The running job is unaffected and the pool drains promptly once it ends.
    release.notify_waiters();
    running.await.unwrap();
    assert!(exec.shutdown_graceful(Duration::from_secs(1)).await);
    assert_eq!(exec.metrics().completed, 1);
}

#[r2e_core::test]
async fn graceful_shutdown_wakes_on_the_last_job_alone() {
    // A single running job: the only `RunningGuard` drop is the one taking
    // `drain_count` from 1 to 0, so the drain returns only if that drop
    // notifies. With several jobs an earlier wakeup can mask a missed one.
    let exec = PoolExecutor::new(ExecutorConfig::default());
    let handle = exec
        .submit(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
        })
        .expect("submit ok");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(exec.metrics().running, 1);

    let started = std::time::Instant::now();
    let drained = exec.shutdown_graceful(Duration::from_secs(3)).await;
    assert!(drained, "the last job's completion must wake the drain");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the drain must return when the job ends, not at its timeout: {:?}",
        started.elapsed()
    );
    handle.await.expect("the job completes");
}

#[r2e_core::test]
async fn accessors_report_the_configuration_and_shutdown_state() {
    let exec = PoolExecutor::new(ExecutorConfig {
        max_concurrent: 3,
        queue_capacity: 8,
        shutdown_timeout: Duration::from_secs(5),
    });
    assert_eq!(exec.max_concurrent(), 3);
    assert!(!exec.is_shut_down(), "a fresh pool is not shut down");
    exec.shutdown();
    assert!(exec.is_shut_down());
}

