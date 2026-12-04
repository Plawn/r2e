//! Tests for `backend::state` — outcome-aware poller dispatch (P1.1).

use std::any::TypeId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use r2e_events::backend::{BackendState, DeserializerFn, DispatchOutcome, Handler, TopicRegistry};
use r2e_events::{DlqPublisher, EventEnvelope, EventMetadata, HandlerResult, RetryPolicy};
use serde::{Deserialize, Serialize};

struct TestEvent;

fn test_deserializer() -> DeserializerFn {
    Arc::new(|_bytes: &[u8]| Ok(Arc::new(TestEvent) as Arc<dyn std::any::Any + Send + Sync>))
}

fn failing_deserializer() -> DeserializerFn {
    Arc::new(|_bytes: &[u8]| Err("bad payload".to_string()))
}

fn counting_handler(calls: Arc<AtomicUsize>, result: fn() -> HandlerResult) -> Handler {
    Arc::new(move |_event, _meta| {
        calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { result() })
    })
}

fn new_state() -> Arc<BackendState> {
    Arc::new(BackendState::new(TopicRegistry::default()))
}

#[test]
fn default_topic_is_cached_by_type_id() {
    let state = new_state();

    let first = state.resolve_topic::<TestEvent>();
    let second = state.resolve_topic::<TestEvent>();

    assert_eq!(&*first, "backend_state.TestEvent");
    assert!(Arc::ptr_eq(&first, &second));
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_all_ack() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Ack);
    state
        .register_handler_with_deserializer::<TestEvent>(handler, test_deserializer())
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_nack_without_dlq_is_nack() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Nack("boom".into()));
    state
        .register_handler_with_deserializer::<TestEvent>(handler, test_deserializer())
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Nack);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_one_nack_among_acks_is_nack() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(calls.clone(), || HandlerResult::Ack),
            test_deserializer(),
        )
        .await;
    state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(calls.clone(), || HandlerResult::Nack("boom".into())),
            test_deserializer(),
        )
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Nack);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_nack_with_dlq_capture_is_ack() {
    let published: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let published_clone = published.clone();
    let dlq: DlqPublisher = Arc::new(move |topic, _payload, _meta| {
        let published = published_clone.clone();
        Box::pin(async move {
            published.lock().unwrap().push(topic);
            Ok(())
        })
    });
    let state = Arc::new(BackendState::with_dlq_publisher(
        TopicRegistry::default(),
        Some(dlq),
    ));

    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Nack("boom".into()));
    let policy = RetryPolicy {
        max_retries: 0,
        ..Default::default()
    }
    .with_dlq("dead-letters");
    state
        .register_handler_full::<serde_json::Value>(
            handler,
            Some(test_deserializer()),
            None,
            Some(policy),
        )
        .await;

    let completion = state
        .dispatch_from_poller_tracked(
            TypeId::of::<serde_json::Value>(),
            b"{}",
            EventMetadata::new(),
        )
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    assert_eq!(*published.lock().unwrap(), vec!["dead-letters".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_no_handlers_is_ack() {
    let state = new_state();
    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;
    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_deserialize_failure_is_ack() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Ack);
    state
        .register_handler_with_deserializer::<TestEvent>(handler, failing_deserializer())
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"not json", EventMetadata::new())
        .await;

    // Poison messages are dropped (acked), not redelivered forever.
    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn poison_message_routes_to_matching_dlqs_and_acks() {
    let published: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let published_clone = published.clone();
    let dlq: DlqPublisher = Arc::new(move |topic, _payload, _meta| {
        let published = published_clone.clone();
        Box::pin(async move {
            published.lock().unwrap().push(topic);
            Ok(())
        })
    });
    let state = Arc::new(BackendState::with_dlq_publisher(
        TopicRegistry::default(),
        Some(dlq),
    ));

    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Ack);
    let policy = RetryPolicy {
        max_retries: 0,
        ..Default::default()
    }
    .with_dlq("poison-dlq");
    state
        .register_handler_full::<serde_json::Value>(
            handler,
            Some(failing_deserializer()),
            None,
            Some(policy),
        )
        .await;

    let completion = state
        .dispatch_from_poller_tracked(
            TypeId::of::<serde_json::Value>(),
            b"garbage",
            EventMetadata::new(),
        )
        .await;

    // Undecodable payload: parked in the configured DLQ, then acked away.
    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    assert_eq!(*published.lock().unwrap(), vec!["poison-dlq".to_string()]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_dispatch_panicking_handler_is_nack() {
    let state = new_state();
    let handler: Handler = Arc::new(|_event, _meta| Box::pin(async { panic!("handler blew up") }));
    state
        .register_handler_with_deserializer::<TestEvent>(handler, test_deserializer())
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Nack);
}

#[tokio::test(flavor = "multi_thread")]
async fn poison_message_with_unavailable_dlq_is_nack() {
    let state = new_state();
    let policy = RetryPolicy {
        max_retries: 0,
        ..Default::default()
    }
    .with_dlq("poison-dlq");
    state
        .register_handler_full::<serde_json::Value>(
            counting_handler(Arc::new(AtomicUsize::new(0)), || HandlerResult::Ack),
            Some(failing_deserializer()),
            None,
            Some(policy),
        )
        .await;

    let completion = state
        .dispatch_from_poller_tracked(
            TypeId::of::<serde_json::Value>(),
            b"garbage",
            EventMetadata::new(),
        )
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Nack);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_dlq_publish_keeps_source_unacked() {
    let dlq: DlqPublisher = Arc::new(|_topic, _payload, _meta| {
        Box::pin(async {
            Err(r2e_events::EventBusError::Connection(
                "DLQ unavailable".into(),
            ))
        })
    });
    let state = Arc::new(BackendState::with_dlq_publisher(
        TopicRegistry::default(),
        Some(dlq),
    ));
    let policy = RetryPolicy {
        max_retries: 0,
        ..Default::default()
    }
    .with_dlq("dead-letters");
    state
        .register_handler_full::<serde_json::Value>(
            counting_handler(Arc::new(AtomicUsize::new(0)), || {
                HandlerResult::Nack("boom".into())
            }),
            Some(test_deserializer()),
            None,
            Some(policy),
        )
        .await;

    let completion = state
        .dispatch_from_poller_tracked(
            TypeId::of::<serde_json::Value>(),
            b"{}",
            EventMetadata::new(),
        )
        .await;

    assert_eq!(completion.outcome().await, DispatchOutcome::Nack);
}

#[tokio::test(flavor = "multi_thread")]
async fn untracked_dispatch_still_runs_handlers() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Ack);
    state
        .register_handler_with_deserializer::<TestEvent>(handler, test_deserializer())
        .await;

    state
        .dispatch_from_poller(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;

    // Fire-and-forget: wait for the in-flight handler to finish.
    state
        .wait_in_flight(std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn unregistering_last_handler_allows_first_subscriber_retry() {
    let state = new_state();
    let (id, is_first) = state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(Arc::new(AtomicUsize::new(0)), || HandlerResult::Ack),
            test_deserializer(),
        )
        .await;
    assert!(is_first);

    state
        .unregister_handler(TypeId::of::<TestEvent>(), id)
        .await;

    let (_retry_id, retry_is_first) = state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(Arc::new(AtomicUsize::new(0)), || HandlerResult::Ack),
            test_deserializer(),
        )
        .await;
    assert!(retry_is_first);
}

// --- Request-reply responder registry (BackendState) ---

#[derive(Serialize, Deserialize)]
struct Ping {
    n: i64,
}

#[derive(Serialize, Deserialize)]
struct Pong {
    n: i64,
}

#[tokio::test(flavor = "multi_thread")]
async fn responder_invoke_returns_serialized_reply() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|env: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: env.event.n + 1 })
        })
        .await
        .unwrap();

    let payload = r2e_core::json::to_vec(&Ping { n: 41 }).unwrap();
    let reply = state
        .invoke_responder(TypeId::of::<Ping>(), &payload, EventMetadata::new())
        .await
        .expect("responder registered")
        .expect("responder succeeded");
    let pong: Pong = r2e_core::json::from_slice(&reply).unwrap();
    assert_eq!(pong.n, 42);
}

#[tokio::test(flavor = "multi_thread")]
async fn responder_error_surfaces_as_err_bytes() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|_env: EventEnvelope<Ping>| async move {
            Err::<Pong, String>("nope".to_string())
        })
        .await
        .unwrap();

    let payload = r2e_core::json::to_vec(&Ping { n: 1 }).unwrap();
    let result = state
        .invoke_responder(TypeId::of::<Ping>(), &payload, EventMetadata::new())
        .await
        .expect("responder registered");
    assert_eq!(result, Err("nope".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn invoke_without_responder_is_none() {
    let state = new_state();
    let result = state
        .invoke_responder(TypeId::of::<Ping>(), b"{}", EventMetadata::new())
        .await;
    assert!(result.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn second_responder_for_same_type_is_rejected() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|_e: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: 0 })
        })
        .await
        .unwrap();
    let second = state
        .register_responder::<Ping, Pong, String, _, _>(|_e: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: 1 })
        })
        .await;
    assert!(second.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn unregister_responder_allows_reregistration() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|_e: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: 0 })
        })
        .await
        .unwrap();
    state.unregister_responder(TypeId::of::<Ping>()).await;
    state
        .register_responder::<Ping, Pong, String, _, _>(|e: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: e.event.n * 2 })
        })
        .await
        .expect("re-registration after unregister should succeed");

    let payload = r2e_core::json::to_vec(&Ping { n: 21 }).unwrap();
    let reply = state
        .invoke_responder(TypeId::of::<Ping>(), &payload, EventMetadata::new())
        .await
        .unwrap()
        .unwrap();
    let pong: Pong = r2e_core::json::from_slice(&reply).unwrap();
    assert_eq!(pong.n, 42);
}

// --- build_reply: single-sourced outcome mapping ---

#[tokio::test(flavor = "multi_thread")]
async fn build_reply_success_has_no_error() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|env: EventEnvelope<Ping>| async move {
            Ok::<Pong, String>(Pong { n: env.event.n + 1 })
        })
        .await
        .unwrap();

    let payload = r2e_core::json::to_vec(&Ping { n: 41 }).unwrap();
    let (bytes, error) = state
        .build_reply(TypeId::of::<Ping>(), &payload, EventMetadata::new())
        .await;
    assert!(error.is_none());
    let pong: Pong = r2e_core::json::from_slice(&bytes).unwrap();
    assert_eq!(pong.n, 42);
}

#[tokio::test(flavor = "multi_thread")]
async fn build_reply_responder_error_carries_message_and_placeholder() {
    let state = new_state();
    state
        .register_responder::<Ping, Pong, String, _, _>(|_env: EventEnvelope<Ping>| async move {
            Err::<Pong, String>("nope".to_string())
        })
        .await
        .unwrap();

    let payload = r2e_core::json::to_vec(&Ping { n: 1 }).unwrap();
    let (bytes, error) = state
        .build_reply(TypeId::of::<Ping>(), &payload, EventMetadata::new())
        .await;
    assert_eq!(error.as_deref(), Some("nope"));
    // Non-empty placeholder payload (some brokers reject empty payloads).
    assert_eq!(bytes, b"null".to_vec());
}

#[tokio::test(flavor = "multi_thread")]
async fn build_reply_without_responder_always_produces_error() {
    // A missing responder must produce an error reply, never a silent drop.
    let state = new_state();
    let (bytes, error) = state
        .build_reply(TypeId::of::<Ping>(), b"{}", EventMetadata::new())
        .await;
    assert_eq!(
        error.as_deref(),
        Some("no responder registered for request type")
    );
    assert_eq!(bytes, b"null".to_vec());
}

// ── Bookkeeping primitives ─────────────────────────────────────────────

#[test]
fn check_shutdown_follows_the_flag() {
    let state = new_state();
    assert!(state.check_shutdown().is_ok());
    state.shutdown.store(true, Ordering::SeqCst);
    assert!(matches!(
        state.check_shutdown(),
        Err(r2e_events::EventBusError::Shutdown)
    ));
}

#[test]
fn handler_ids_are_consecutive_from_one() {
    let state = new_state();
    let first = state.next_handler_id();
    assert_eq!(state.next_handler_id(), first + 1);
    assert_eq!(state.next_handler_id(), first + 2);
}

#[test]
fn topics_are_ensured_only_once_marked() {
    let state = new_state();
    assert!(!state.is_topic_ensured("orders"));
    state.set_topic_ensured("orders");
    assert!(state.is_topic_ensured("orders"));
    assert!(!state.is_topic_ensured("payments"));
}

#[test]
fn cancel_all_pollers_cancels_every_registered_token() {
    let state = new_state();
    let a = state.register_poller_cancel(TypeId::of::<TestEvent>());
    let b = state.register_poller_cancel(TypeId::of::<Ping>());
    assert!(!a.is_cancelled() && !b.is_cancelled());
    state.cancel_all_pollers();
    assert!(a.is_cancelled(), "first poller cancelled");
    assert!(b.is_cancelled(), "second poller cancelled");
}

#[test]
fn explicit_topics_win_over_the_type_name() {
    let mut registry = TopicRegistry::default();
    assert!(registry.get(TypeId::of::<TestEvent>()).is_none());
    registry.register::<TestEvent>("orders");
    registry.register_by_type_id(TypeId::of::<Ping>(), "pings");
    assert_eq!(registry.get(TypeId::of::<TestEvent>()).as_deref(), Some("orders"));
    assert_eq!(registry.get(TypeId::of::<Ping>()).as_deref(), Some("pings"));

    let state = Arc::new(BackendState::new(registry));
    assert_eq!(&*state.resolve_topic::<TestEvent>(), "orders");
    assert_eq!(&*state.resolve_topic::<Ping>(), "pings");
}

#[test]
fn instance_ids_are_uniformly_random() {
    // `hi ^ lo` keeps the bits balanced; `|` or `&` would skew the mean
    // popcount to ~48 or ~16.
    let total: u32 = (0..256)
        .map(|_| r2e_events::backend::instance_id().count_ones())
        .sum();
    let mean = total as f64 / 256.0;
    assert!((26.0..38.0).contains(&mean), "mean popcount {mean}");
}

#[r2e_core::test(flavor = "multi_thread")]
async fn json_registration_reports_the_first_subscriber_and_decodes() {
    let state = new_state();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicUsize::new(0));
    let s = seen.clone();
    let c = calls.clone();
    let handler: Handler = Arc::new(move |event, _meta| {
        c.fetch_add(1, Ordering::SeqCst);
        let n = event.downcast_ref::<Ping>().expect("a Ping").n;
        s.store(n as usize, Ordering::SeqCst);
        Box::pin(async { HandlerResult::Ack })
    });

    let (id1, first) = state.register_handler::<Ping>(handler.clone()).await;
    let (id2, second) = state.register_handler::<Ping>(handler).await;
    assert!(first, "first handler for the type");
    assert!(!second, "second handler is not first");
    assert_eq!(id2, id1 + 1);

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<Ping>(), br#"{"n":7}"#, EventMetadata::new())
        .await;
    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(seen.load(Ordering::SeqCst), 7);
}

async fn configured_dispatch(hint: Option<TypeId>) -> (usize, usize) {
    let state = new_state();
    let a = Arc::new(AtomicUsize::new(0));
    let b = Arc::new(AtomicUsize::new(0));
    state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(a.clone(), || HandlerResult::Ack),
            test_deserializer(),
        )
        .await;
    let (id_b, _) = state
        .register_handler_with_deserializer::<TestEvent>(
            counting_handler(b.clone(), || HandlerResult::Ack),
            test_deserializer(),
        )
        .await;

    // Only handler B gets the rejecting filter.
    state
        .configure_handler(id_b, Some(Arc::new(|_m: &EventMetadata| false)), None, hint)
        .await;

    let completion = state
        .dispatch_from_poller_tracked(TypeId::of::<TestEvent>(), b"{}", EventMetadata::new())
        .await;
    assert_eq!(completion.outcome().await, DispatchOutcome::Ack);
    (a.load(Ordering::SeqCst), b.load(Ordering::SeqCst))
}

#[r2e_core::test(flavor = "multi_thread")]
async fn configure_handler_targets_the_handler_by_id_with_a_hint() {
    assert_eq!(configured_dispatch(Some(TypeId::of::<TestEvent>())).await, (1, 0));
}

#[r2e_core::test(flavor = "multi_thread")]
async fn configure_handler_targets_the_handler_by_id_without_a_hint() {
    assert_eq!(configured_dispatch(None).await, (1, 0));
}

#[r2e_core::test(flavor = "multi_thread")]
async fn exponential_retry_doubles_the_delay() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = counting_handler(calls.clone(), || HandlerResult::Nack("no".into()));
    let policy = RetryPolicy {
        max_retries: 3,
        retry_delay: std::time::Duration::from_millis(20),
        exponential_backoff: true,
        dead_letter_topic: None,
    };
    let event: Arc<dyn std::any::Any + Send + Sync> = Arc::new(TestEvent);

    let start = std::time::Instant::now();
    let result =
        BackendState::invoke_with_retry(&handler, &event, &EventMetadata::new(), &policy).await;
    let elapsed = start.elapsed();

    assert!(matches!(result, HandlerResult::Nack(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    // 20 + 40 + 80 ms.
    assert!(
        elapsed >= std::time::Duration::from_millis(140),
        "elapsed {elapsed:?}"
    );
}

#[r2e_core::test(flavor = "multi_thread")]
async fn completion_forwarder_sends_key_and_outcome() {
    use r2e_events::backend::{spawn_completion_forwarder, DispatchCompletion};

    let (tx, mut rx) = r2e_core::rt::sync::mpsc::channel(4);
    spawn_completion_forwarder(DispatchCompletion::resolved(DispatchOutcome::Nack), (3u32, 42u64), tx);
    let got = r2e_core::rt::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("forwarded in time");
    assert_eq!(got, Some(((3, 42), DispatchOutcome::Nack)));
}
