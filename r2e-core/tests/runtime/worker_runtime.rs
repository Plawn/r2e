//! Worker runtime accessors and lifecycle edges not pinned by
//! `worker_scopes`: slot identity and CPU, every `WorkerState` round trip,
//! `wait_until` / `wait_all_exited`, mailbox broadcast counts and receiver
//! surface, `WorkerHarness` accessors / `shutdown` / `Drop`, `WorkerHealth`,
//! the `server.workers` cap, and the sharded worker exit / drain states.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use r2e_core::builtins::Health;
use r2e_core::config::R2eConfig;
use r2e_core::rt::sync::oneshot;
use r2e_core::rt::CancelToken;
use r2e_core::runtime::worker::{
    BoxError, LocalBoxFuture, PerWorkerServiceFactory, WorkerContext, WorkerService,
};
use r2e_core::runtime::sharded::{parse_workers, MAX_WORKERS};
use r2e_core::{
    AffinityError, MailboxError, Mailboxes, WorkerHarness, WorkerHealth, WorkerInfo,
    WorkerRole, WorkerSet, WorkerState,
};
use r2e_core::AppBuilder;
use tower::ServiceExt;


// ── WorkerSlot ──────────────────────────────────────────────────────────

#[test]
fn worker_slots_report_their_own_index() {
    let set = WorkerSet::new();
    set.configure(3);
    for id in 0..3 {
        assert_eq!(set.slot(id).unwrap().id(), id);
    }
    assert!(set.slot(3).is_none());
}

#[test]
fn worker_slot_cpu_round_trips_and_clears() {
    let set = WorkerSet::new();
    set.configure(1);
    let slot = set.slot(0).unwrap();
    assert_eq!(slot.cpu(), None, "unpinned by default");
    slot.set_cpu(Some(3));
    assert_eq!(slot.cpu(), Some(3));
    slot.set_cpu(Some(0));
    assert_eq!(slot.cpu(), Some(0));
    slot.set_cpu(None);
    assert_eq!(slot.cpu(), None, "None clears the pin");
}

#[test]
fn every_worker_state_round_trips_through_a_slot() {
    let set = WorkerSet::new();
    set.configure(1);
    let slot = set.slot(0).unwrap();
    for state in WorkerState::ALL {
        slot.set_state(state);
        assert_eq!(slot.state(), state);
        assert_eq!(slot.snapshot().state, state);
    }
}

// ── WorkerSet waits ─────────────────────────────────────────────────────

#[r2e_core::test]
async fn wait_until_blocks_until_the_predicate_holds() {
    let set = WorkerSet::new();
    set.configure(2);
    let waiter = {
        let set = set.clone();
        r2e_core::rt::spawn(async move {
            set.wait_until(|s| s.all_in(WorkerState::Draining)).await;
        })
    };
    set.slot(0).unwrap().set_state(WorkerState::Draining);
    r2e_core::rt::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished(), "one worker is still unstarted");
    set.slot(1).unwrap().set_state(WorkerState::Draining);
    r2e_core::rt::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("the waiter wakes once every worker drains")
        .unwrap();
}

#[r2e_core::test]
async fn wait_all_exited_counts_failed_workers_as_gone() {
    let set = WorkerSet::new();
    set.configure(2);
    let waiter = {
        let set = set.clone();
        r2e_core::rt::spawn(async move { set.wait_all_exited().await })
    };
    set.slot(0).unwrap().set_state(WorkerState::Exited);
    set.slot(1).unwrap().set_state(WorkerState::Parked);
    r2e_core::rt::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished(), "a parked worker has not exited");
    set.slot(1).unwrap().fail("boom");
    r2e_core::rt::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("Exited + Failed is all gone")
        .unwrap();
}

// ── Worker identities ───────────────────────────────────────────────────

#[test]
fn worker_role_labels_are_stable() {
    assert_eq!(WorkerRole::DataPlane.as_str(), "data");
    assert_eq!(WorkerRole::ControlPlane.as_str(), "control");
}

#[test]
fn worker_identities_carry_their_cpu() {
    let token = CancelToken::new();
    assert_eq!(WorkerContext::new(0, 1, Some(5), token.clone()).cpu(), Some(5));
    assert_eq!(WorkerContext::new(0, 1, None, token).cpu(), None);
    assert_eq!(
        WorkerInfo::new(1, 2, Some(7), WorkerRole::DataPlane).cpu(),
        Some(7)
    );
    assert_eq!(WorkerInfo::new(1, 2, None, WorkerRole::DataPlane).cpu(), None);
}

#[test]
fn uninstall_forgets_the_thread_identity() {
    std::thread::spawn(|| {
        WorkerInfo::new(0, 1, None, WorkerRole::DataPlane).install();
        assert_eq!(WorkerInfo::current().map(|w| w.id()), Some(0));
        WorkerInfo::uninstall();
        assert!(WorkerInfo::current().is_none());
    })
    .join()
    .unwrap();
}

#[test]
fn worker_context_socket_adoption_refuses_a_foreign_thread() {
    /// Smuggles a context onto another thread — exactly the misuse the
    /// assertion exists to catch.
    struct ForceSend(WorkerContext);
    // SAFETY: test-only. The context's fields are plain data plus a
    // `CancelToken` (itself `Send`); the `!Send` marker is a policy, which
    // this test deliberately breaks to exercise its runtime check.
    unsafe impl Send for ForceSend {}

    let ctx = ForceSend(WorkerContext::new(0, 1, None, CancelToken::new()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let err = std::thread::spawn(move || {
        let ctx = ctx;
        let _ = ctx.0.adopt_tcp_listener(listener);
    })
    .join()
    .expect_err("adoption off the worker thread panics");
    let msg = err
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| err.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default();
    assert!(
        msg.contains("WorkerContext::adopt_tcp_listener called off worker 0 thread"),
        "{msg}"
    );
}

#[test]
fn affinity_io_errors_expose_their_source() {
    use std::error::Error;
    let io = AffinityError::from(std::io::Error::other("bind failed"));
    assert_eq!(io.source().map(|s| s.to_string()).as_deref(), Some("bind failed"));
    assert!(AffinityError::Unsupported { transport: "tcp" }.source().is_none());
}

// ── Mailboxes ───────────────────────────────────────────────────────────

/// Three workers configured, each with a mailbox attached from a
/// hand-built context (no harness: attaching only needs the index).
fn three_mailboxes() -> (Mailboxes<u32>, Vec<r2e_core::Mailbox<u32>>) {
    let set = WorkerSet::new();
    set.configure(3);
    let mail = Mailboxes::new(set, 4);
    let inboxes = (0..3)
        .map(|id| {
            mail.attach(&WorkerContext::new(id, 3, None, CancelToken::new()))
                .unwrap()
        })
        .collect();
    (mail, inboxes)
}

#[test]
fn mailboxes_expose_the_set_they_report_into() {
    let (mail, _inboxes) = three_mailboxes();
    assert_eq!(mail.worker_set().workers(), 3);
    assert_eq!(mail.attached(), 3);
}

#[test]
fn a_mailbox_knows_its_worker_and_hands_out_queued_messages() {
    let (mail, mut inboxes) = three_mailboxes();
    let ids: Vec<usize> = inboxes.iter().map(|i| i.worker()).collect();
    assert_eq!(ids, vec![0, 1, 2]);
    let inbox = &mut inboxes[2];
    assert_eq!(inbox.try_recv(), None, "nothing queued yet");
    mail.try_send_to(2, 42).unwrap();
    assert_eq!(inbox.try_recv(), Some(42));
    assert_eq!(inbox.try_recv(), None);
}

#[r2e_core::test]
async fn a_closed_mailbox_refuses_new_messages() {
    let (mail, mut inboxes) = three_mailboxes();
    inboxes[1].close();
    assert_eq!(mail.send_to(1, 7).await, Err(MailboxError::Closed(1)));
    assert!(mail.send_to(0, 7).await.is_ok());
}

#[r2e_core::test]
async fn broadcast_counts_the_workers_it_reached() {
    let (mail, mut inboxes) = three_mailboxes();
    assert_eq!(mail.broadcast(9).await, 3);
    for inbox in &mut inboxes {
        assert_eq!(inbox.try_recv(), Some(9));
    }
    inboxes[0].close();
    assert_eq!(mail.broadcast(10).await, 2, "a closed box is skipped");
}

#[r2e_core::test]
async fn broadcast_with_counts_the_workers_it_reached() {
    let (mail, mut inboxes) = three_mailboxes();
    let built = AtomicUsize::new(0);
    let make = || built.fetch_add(1, Ordering::SeqCst) as u32;
    assert_eq!(mail.broadcast_with(make).await, 3);
    let got: Vec<Option<u32>> = inboxes.iter_mut().map(|i| i.try_recv()).collect();
    assert_eq!(got, vec![Some(0), Some(1), Some(2)]);
    inboxes[2].close();
    assert_eq!(mail.broadcast_with(|| 0).await, 2, "a closed box is skipped");
}

#[r2e_core::test]
async fn without_a_sized_set_every_target_is_not_attached() {
    // A non-sharded app: the set has no workers, so an out-of-range index
    // cannot be told apart from a worker that never attached.
    let mail: Mailboxes<u32> = Mailboxes::new(WorkerSet::new(), 1);
    assert_eq!(mail.send_to(0, 1).await, Err(MailboxError::NotAttached(0)));
    assert_eq!(mail.send_to(5, 1).await, Err(MailboxError::NotAttached(5)));
}

// ── WorkerHarness ───────────────────────────────────────────────────────

#[r2e_core::test]
async fn harness_reports_its_size_and_cancels_its_token_on_shutdown() {
    let h = WorkerHarness::start(3, vec![]).await.unwrap();
    assert_eq!(h.workers(), 3);
    let token = h.shutdown_token();
    assert!(!token.is_cancelled());
    h.shutdown().await;
    assert!(token.is_cancelled(), "the token handed out is the live one");
}

#[r2e_core::test]
async fn dropping_a_harness_cancels_and_joins_its_workers() {
    let h = WorkerHarness::start(2, vec![]).await.unwrap();
    let set = h.worker_set().clone();
    let token = h.shutdown_token();
    drop(h);
    assert!(token.is_cancelled());
    assert!(
        set.all_in(WorkerState::Exited),
        "Drop joins the threads: {:?}",
        set.states()
    );
}

/// A worker service whose shutdown needs the control plane to make progress:
/// it waits (bounded) for a message a control-plane task sends.
struct NeedsControlPlane {
    rx: Option<oneshot::Receiver<()>>,
    got: Arc<Mutex<Option<bool>>>,
}

impl WorkerService for NeedsControlPlane {
    fn shutdown(mut self: Box<Self>) -> LocalBoxFuture<'static, ()> {
        let rx = self.rx.take().unwrap();
        let got = self.got.clone();
        Box::pin(async move {
            let ok = r2e_core::rt::timeout(Duration::from_secs(2), rx)
                .await
                .is_ok_and(|r| r.is_ok());
            *got.lock().unwrap() = Some(ok);
        })
    }
}

#[r2e_core::test(flavor = "current_thread")]
async fn harness_shutdown_keeps_the_calling_runtime_free() {
    let (tx, rx) = oneshot::channel();
    let rx = Arc::new(Mutex::new(Some(rx)));
    let got = Arc::new(Mutex::new(None));
    let factory = {
        let got = got.clone();
        PerWorkerServiceFactory::new(move |_ctx: WorkerContext| {
            let rx = rx.lock().unwrap().take();
            let got = got.clone();
            async move { Ok::<_, BoxError>(NeedsControlPlane { rx, got }) }
        })
    };
    let h = WorkerHarness::start(1, vec![factory]).await.unwrap();
    // Sent by this (single-threaded) runtime once shutdown has begun: only an
    // `await`ing shutdown lets it run while the worker winds down.
    let sender = r2e_core::rt::spawn(async move {
        r2e_core::rt::sleep(Duration::from_millis(50)).await;
        let _ = tx.send(());
    });
    h.shutdown().await;
    let _ = sender.await;
    assert_eq!(*got.lock().unwrap(), Some(true));
}

// ── WorkerHealth ────────────────────────────────────────────────────────

async fn health(router: r2e_core::http::Routes) -> (u16, String) {
    let req = r2e_core::http::Request::builder()
        .uri("/health")
        .body(r2e_core::http::Body::empty())
        .unwrap();
    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[r2e_core::test]
async fn worker_health_reports_every_worker_that_is_not_serving() {
    let set = WorkerSet::new();
    set.configure(2);
    let router = AppBuilder::new()
        .provide(set.clone())
        .plugin(Health::builder().build())
        .plugin(WorkerHealth::new().name("shards"))
        .build_state()
        .await
        .build();

    let (status, body) = health(router.clone()).await;
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("\"shards\""), "custom name: {body}");
    assert!(body.contains("worker 0: unstarted"), "{body}");
    assert!(body.contains("worker 1: unstarted"), "{body}");

    set.slot(0).unwrap().set_state(WorkerState::Serving);
    set.slot(1).unwrap().fail("no socket");
    let (status, body) = health(router.clone()).await;
    assert_eq!(status, 503, "{body}");
    assert!(!body.contains("worker 0"), "a serving worker is fine: {body}");
    assert!(body.contains("worker 1: failed (no socket)"), "{body}");

    set.slot(1).unwrap().set_state(WorkerState::Serving);
    let (status, body) = health(router).await;
    assert_eq!(status, 200, "{body}");
}

#[r2e_core::test]
async fn worker_health_defaults_to_the_workers_name() {
    let set = WorkerSet::new();
    let app = AppBuilder::new()
        .provide(set)
        .plugin(Health::builder().build())
        .plugin(WorkerHealth::default())
        .build_state()
        .await;
    let (status, body) = health(app.build()).await;
    assert_eq!(status, 200, "vacuously up without workers: {body}");
    assert!(body.contains("\"workers\""), "{body}");
}

// ── server.workers cap ──────────────────────────────────────────────────

#[test]
fn parse_workers_accepts_the_cap_itself() {
    let config = R2eConfig::from_yaml_str(&format!(
        "server:\n  workers: {}\n",
        MAX_WORKERS
    ))
    .unwrap();
    assert_eq!(
        parse_workers(Some(&config)).unwrap(),
        Some(MAX_WORKERS as usize)
    );
}

// ── Sharded serving: worker exit and drain states ───────────────────────
//
// Compiled out under `dev-reload`: that feature makes `run()` ignore
// `server.workers` (single listener), so these tests could not shard. The
// mutants they kill are therefore unreachable in the all-features mutation
// config; run them with `cargo test -p r2e-core --test runtime` (default
// features) — see docs/mutants/r2e-core-2026-11-30/sharded.md.

#[cfg(all(
    unix,
    not(feature = "dev-reload"),
    not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
))]
mod sharded {
    use super::*;
    use super::super::shutdown_budget::{capturing, current_thread_rt};
    use std::io::{Read, Write};
    use r2e_core::http::routing::get;
    use r2e_core::http::Routes;

    fn free_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        port
    }

    fn config(port: u16) -> R2eConfig {
        R2eConfig::from_yaml_str(&format!("server:\n  workers: 2\n  port: {port}\n")).unwrap()
    }

    /// A current_thread control plane is warned about; once `run()` returns,
    /// every worker has exited (none is left parked).
    #[test]
    fn sharded_workers_all_exit_and_a_current_thread_control_plane_is_warned() {
        let (captured, subscriber) = capturing();
        let set = tracing::subscriber::with_default(subscriber, || {
            current_thread_rt().block_on(async {
                let port = free_port();
                let app = AppBuilder::new()
                    .override_config(config(port))
                    .load_config::<()>()
                    .build_state()
                    .await
                    .prepare(&format!("127.0.0.1:{port}"));
                let set = app.worker_set();
                let stop = app.stop_handle();
                let watcher = {
                    let set = set.clone();
                    r2e_core::rt::spawn(async move {
                        set.wait_all_serving().await;
                        stop.stop();
                    })
                };
                r2e_core::rt::timeout(Duration::from_secs(20), app.run())
                    .await
                    .expect("sharded run returns")
                    .expect("sharded run succeeds");
                watcher.await.unwrap();
                set
            })
        });
        assert_eq!(set.states(), vec![WorkerState::Exited; 2]);
        assert!(
            captured.contains("non-multi-thread runtime"),
            "{}",
            captured.dump()
        );
    }

    static SLOW_WORKER: AtomicUsize = AtomicUsize::new(0);

    /// The worker that holds an in-flight request flips to `Draining` as soon
    /// as shutdown is signalled — before that request finishes — so readiness
    /// drops at the start of the drain, not at its end.
    #[r2e_core::test(worker_threads = 4)]
    async fn a_busy_worker_reports_draining_while_its_request_is_in_flight() {
        let port = free_port();
        let router: Routes<_> = Routes::new().route(
            "/slow",
            get(|_, _| async {
                let id = WorkerInfo::current().map_or(usize::MAX, |w| w.id());
                SLOW_WORKER.store(id + 1, Ordering::SeqCst);
                r2e_core::rt::sleep(Duration::from_secs(3)).await;
                "slow"
            }),
        );
        let app = AppBuilder::new()
            .override_config(config(port))
            .load_config::<()>()
            .build_state()
            .await
            .merge_router(router)
            .prepare(&format!("127.0.0.1:{port}"));
        let set = app.worker_set();
        let stop = app.stop_handle();
        let server = r2e_core::rt::spawn(app.run());
        set.wait_all_serving().await;

        let client = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .unwrap();
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf);
            buf
        });
        let busy = r2e_core::rt::timeout(Duration::from_secs(5), async {
            loop {
                let v = SLOW_WORKER.load(Ordering::SeqCst);
                if v != 0 {
                    return v - 1;
                }
                r2e_core::rt::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the slow request reached a worker");
        assert!(busy < 2, "handled on a worker: {busy}");

        stop.stop();
        let slot = set.slot(busy).unwrap();
        r2e_core::rt::timeout(Duration::from_secs(1), async {
            while slot.state() == WorkerState::Serving {
                r2e_core::rt::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the busy worker leaves Serving while its request runs");
        assert_eq!(slot.state(), WorkerState::Draining);
        assert!(!client.is_finished(), "the request is still in flight");

        let response = client.join().unwrap();
        assert!(response.contains("slow"), "{response}");
        server.await.unwrap().unwrap();
    }
}
