use r2e_events_iggy::{sanitize_topic_name, IggyConfig, IggyEventBus, Transport};

// ── Topic name sanitization ──────────────────────────────────────────

#[test]
fn sanitize_double_colon() {
    assert_eq!(
        sanitize_topic_name("my_crate::events::UserCreated"),
        "my_crate.events.UserCreated"
    );
}

#[test]
fn sanitize_with_generics() {
    assert_eq!(
        sanitize_topic_name("my_crate::Wrapper<u32>"),
        "my_crate.Wrapper_u32"
    );
}

#[test]
fn sanitize_simple_name() {
    assert_eq!(sanitize_topic_name("Foo"), "Foo");
}

// ── IggyConfig builder ──────────────────────────────────────────────

#[test]
fn config_defaults() {
    let config = IggyConfig::default();
    assert_eq!(config.address, "127.0.0.1:8090");
    assert_eq!(config.stream_name, "r2e-events");
    assert_eq!(config.consumer_group, "r2e-app");
    assert!(config.auto_create);
    assert_eq!(config.default_partitions, 3);
    assert_eq!(config.poll_batch_size, 1000);
    assert_eq!(config.poll_interval, std::time::Duration::from_millis(10));
    assert!(config.username.is_none());
    assert!(config.password.is_none());
}

#[test]
fn config_builder() {
    let config = IggyConfig::builder()
        .address("10.0.0.1:9090")
        .stream_name("my-stream")
        .consumer_group("my-group")
        .username("user")
        .password("pass")
        .poll_batch_size(50)
        .default_partitions(4)
        .auto_create(false)
        .build();

    assert_eq!(config.address, "10.0.0.1:9090");
    assert_eq!(config.stream_name, "my-stream");
    assert_eq!(config.consumer_group, "my-group");
    assert_eq!(config.username.as_deref(), Some("user"));
    assert_eq!(config.password.as_deref(), Some("pass"));
    assert_eq!(config.poll_batch_size, 50);
    assert_eq!(config.default_partitions, 4);
    assert!(!config.auto_create);
}

#[test]
fn transport_variants() {
    let _tcp = Transport::Tcp;
    let _quic = Transport::Quic;
    let _http = Transport::Http;
    let _default = Transport::default();
    // Default should be Tcp
    assert!(matches!(Transport::default(), Transport::Tcp));
}

// ── Serialization round-trip ─────────────────────────────────────────

#[test]
fn json_roundtrip() {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct TestEvent {
        id: u64,
        name: String,
    }

    let event = TestEvent {
        id: 42,
        name: "Alice".into(),
    };

    let bytes = r2e_core::json::to_vec(&event).unwrap();
    let decoded: TestEvent = r2e_core::json::from_slice(&bytes).unwrap();
    assert_eq!(event, decoded);
}

// ── Compile-time assertions ──────────────────────────────────────────

#[test]
fn iggy_event_bus_is_clone_send_sync() {
    fn assert_clone_send_sync<T: Clone + Send + Sync + 'static>() {}
    assert_clone_send_sync::<IggyEventBus>();
}

// ── Metadata ↔ headers round-trip ────────────────────────────────────

#[test]
fn metadata_roundtrip() {
    use r2e_events::EventMetadata;

    let metadata = EventMetadata::new()
        .with_correlation_id("corr-123")
        .with_partition_key("user-42")
        .with_header("source", "test");

    // Verify fields are set
    assert_eq!(metadata.correlation_id.as_deref(), Some("corr-123"));
    assert_eq!(metadata.partition_key.as_deref(), Some("user-42"));
    assert_eq!(
        metadata.headers.get("source").map(|s| s.as_str()),
        Some("test")
    );
}

// ── Error bridging ───────────────────────────────────────────────────

#[test]
fn error_display() {
    use r2e_events::EventBusError;

    let err = EventBusError::Connection("timeout".into());
    assert!(err.to_string().contains("timeout"));

    let err = EventBusError::Serialization("bad json".into());
    assert!(err.to_string().contains("bad json"));

    let err = EventBusError::Shutdown;
    assert!(err.to_string().contains("shut down"));
}

// ── Request-reply topic naming ───────────────────────────────────────

#[test]
fn request_topic_derives_from_event_topic() {
    use r2e_events::backend::request_topic;

    assert_eq!(
        request_topic("orders.OrderPlaced"),
        "orders.OrderPlaced.requests"
    );
}

#[test]
fn reply_topic_is_instance_scoped() {
    use r2e_events::backend::{instance_id, reply_topic};

    let iid = instance_id();
    let a = reply_topic("r2e-app", iid);
    // `<prefix>.replies.<instance-id-hex>` — prefixed and instance-private.
    assert!(a.starts_with("r2e-app.replies."));
    // Stable for the same instance id.
    assert_eq!(a, reply_topic("r2e-app", iid));
    // Distinct instance ids yield distinct reply topics (so two bus instances
    // in one process never cross-consume each other's replies).
    assert_ne!(
        reply_topic("r2e-app", iid),
        reply_topic("r2e-app", iid.wrapping_add(1))
    );
    // Distinct prefixes yield distinct reply topics.
    assert_ne!(reply_topic("a", iid), reply_topic("b", iid));
}

// ── Request-reply header codec (Iggy round-trip) ─────────────────────

#[test]
fn reply_headers_survive_iggy_message_roundtrip() {
    use iggy::prelude::IggyMessage;
    use r2e_events::backend::{decode_metadata, encode_metadata, encode_reply_headers};
    use r2e_events::EventMetadata;
    use r2e_events_iggy::{headers_from_pairs, reply_headers_from_message};

    // Mirror the request path (bus.rs `request_with`): the user's metadata —
    // including its own `correlation_id` string — is encoded alongside the
    // internal request-reply headers, which live in a dedicated header slot.
    let request_id: u128 = 0x1234_5678_9abc_def0_dead_beef_cafe_babe;
    let metadata = EventMetadata::new()
        .with_correlation_id("user-corr-9")
        .with_header("source", "test");
    let pairs = encode_metadata(&metadata).chain(encode_reply_headers(
        request_id,
        Some("r2e-app.replies.00ff"),
        None,
    ));
    let headers = headers_from_pairs(pairs).expect("valid iggy headers");

    let msg = IggyMessage::builder()
        .payload(bytes::Bytes::from_static(b"{}"))
        .user_headers(headers)
        .build()
        .expect("build message");

    // The internal request-reply id survives in its own slot.
    let decoded = reply_headers_from_message(&msg).expect("reply headers present");
    assert_eq!(decoded.request_id, request_id);
    assert_eq!(decoded.reply_to.as_deref(), Some("r2e-app.replies.00ff"));
    assert!(decoded.reply_error.is_none());

    // The user's metadata.correlation_id survives the round-trip untouched —
    // the internal request id never overwrites it.
    let back_pairs: Vec<(String, String)> = msg
        .user_headers_map()
        .expect("headers readable")
        .expect("headers present")
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().ok()?.to_string(), v.as_str().ok()?.to_string())))
        .collect();
    let meta = decode_metadata(back_pairs.into_iter());
    assert_eq!(meta.correlation_id.as_deref(), Some("user-corr-9"));
    assert_eq!(meta.headers.get("source").map(|s| s.as_str()), Some("test"));
}

#[test]
fn reply_error_header_survives_roundtrip() {
    use iggy::prelude::IggyMessage;
    use r2e_events::backend::encode_reply_headers;
    use r2e_events_iggy::{headers_from_pairs, reply_headers_from_message};

    let request_id: u128 = 42;
    let pairs = encode_reply_headers(request_id, None, Some("boom"));
    let headers = headers_from_pairs(pairs).expect("valid iggy headers");

    // Error replies carry a non-empty placeholder payload (Iggy rejects empty).
    let msg = IggyMessage::builder()
        .payload(bytes::Bytes::from_static(b"null"))
        .user_headers(headers)
        .build()
        .expect("build message");

    let decoded = reply_headers_from_message(&msg).expect("reply headers present");
    assert_eq!(decoded.request_id, request_id);
    assert_eq!(decoded.reply_error.as_deref(), Some("boom"));
}

#[test]
fn plain_message_has_no_reply_headers() {
    use iggy::prelude::IggyMessage;
    use r2e_events_iggy::reply_headers_from_message;

    // A message with no user headers is not part of a request-reply exchange.
    let msg = IggyMessage::builder()
        .payload(bytes::Bytes::from_static(b"payload"))
        .build()
        .expect("build message");

    assert!(reply_headers_from_message(&msg).is_none());
}

// ── Producer batcher ─────────────────────────────────────────────────

#[r2e_core::test]
async fn batcher_coalesces_same_topic_and_partition_key() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use r2e_core::rt;
    use r2e_events_iggy::{run_batcher, BatchKey, PendingItem};

    let sent: Arc<Mutex<Vec<(String, Vec<u32>)>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = sent.clone();

    let (tx, rx) = rt::sync::mpsc::channel(64);
    let task = rt::spawn(run_batcher(
        rx,
        16,
        Duration::from_millis(50),
        move |target: String, msgs: Vec<u32>| {
            let sent = sent_clone.clone();
            async move {
                sent.lock().unwrap().push((target, msgs));
                Ok(())
            }
        },
    ));

    let mut receipts = Vec::new();
    for (topic, pk, id) in [
        ("orders", Some("p1"), 1),
        ("orders", Some("p1"), 2),
        ("orders", Some("p2"), 3),
        ("users", None, 4),
        ("orders", Some("p1"), 5),
        ("users", None, 6),
    ] {
        let (rtx, rrx) = rt::sync::oneshot::channel();
        let target = format!("{topic}:{}", pk.unwrap_or("*"));
        tx.send(PendingItem {
            key: BatchKey {
                topic: Arc::from(topic),
                partition_key: pk.map(str::to_owned),
            },
            target,
            message: id,
            receipt: rtx,
        })
        .await
        .unwrap();
        receipts.push(rrx);
    }

    // Closing the sender triggers immediate drain & flush without waiting for linger.
    drop(tx);
    task.await.unwrap();

    for rx in receipts {
        rx.await.unwrap().expect("receipt ok");
    }

    let batches = sent.lock().unwrap().clone();
    assert_eq!(
        batches,
        vec![
            ("orders:p1".to_string(), vec![1, 2, 5]),
            ("orders:p2".to_string(), vec![3]),
            ("users:*".to_string(), vec![4, 6]),
        ]
    );
}

#[r2e_core::test]
async fn batcher_flushes_immediately_when_max_batch_size_reached() {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use r2e_core::rt;
    use r2e_events_iggy::{run_batcher, BatchKey, PendingItem};

    let sent: Arc<Mutex<Vec<Vec<u32>>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = sent.clone();

    let (tx, rx) = rt::sync::mpsc::channel(64);
    // Deliberately long linger (5s): reaching max_batch_size=4 must flush right away.
    let task = rt::spawn(run_batcher(
        rx,
        4,
        Duration::from_secs(5),
        move |_target: (), msgs: Vec<u32>| {
            let sent = sent_clone.clone();
            async move {
                sent.lock().unwrap().push(msgs);
                Ok(())
            }
        },
    ));

    let start = Instant::now();
    let mut receipts = Vec::new();
    for id in 0..4u32 {
        let (rtx, rrx) = rt::sync::oneshot::channel();
        tx.send(PendingItem {
            key: BatchKey {
                topic: Arc::from("events"),
                partition_key: None,
            },
            target: (),
            message: id,
            receipt: rtx,
        })
        .await
        .unwrap();
        receipts.push(rrx);
    }

    for rx in receipts {
        rx.await.unwrap().expect("receipt ok");
    }
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "batch should flush immediately once full without waiting for linger"
    );

    drop(tx);
    task.await.unwrap();
    assert_eq!(*sent.lock().unwrap(), vec![vec![0, 1, 2, 3]]);
}

#[r2e_core::test]
async fn batcher_propagates_send_error_to_all_receipts_in_group() {
    use std::sync::Arc;
    use std::time::Duration;

    use r2e_core::rt;
    use r2e_events::EventBusError;
    use r2e_events_iggy::{run_batcher, BatchKey, PendingItem};

    let (tx, rx) = rt::sync::mpsc::channel(16);
    let task = rt::spawn(run_batcher(
        rx,
        8,
        Duration::from_millis(5),
        |_target: (), _msgs: Vec<u32>| async move {
            Err(EventBusError::Connection("broker down".into()))
        },
    ));

    let mut receipts = Vec::new();
    for id in 0..3u32 {
        let (rtx, rrx) = rt::sync::oneshot::channel();
        tx.send(PendingItem {
            key: BatchKey {
                topic: Arc::from("events"),
                partition_key: None,
            },
            target: (),
            message: id,
            receipt: rtx,
        })
        .await
        .unwrap();
        receipts.push(rrx);
    }

    drop(tx);
    task.await.unwrap();

    for rx in receipts {
        let err = rx.await.unwrap().expect_err("expected error");
        assert!(
            matches!(err, EventBusError::Connection(ref msg) if msg == "broker down"),
            "unexpected error: {err:?}"
        );
    }
}

#[cfg(feature = "integration")]
#[tokio::test(flavor = "multi_thread")]
async fn live_broker_request_reply_roundtrip() {
    use r2e_events::{EventBus, EventEnvelope, RequestOptions};
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    struct Ping(u32);
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Pong(u32);

    let nonce = r2e_events::backend::instance_id();
    let topic = format!("r2e.integration.iggy.{nonce:016x}");
    let config = IggyConfig::builder()
        .consumer_group(format!("r2e-integration-{nonce:016x}"))
        .build();
    let bus = IggyEventBus::builder(config)
        .topic::<Ping>(topic)
        .connect()
        .await
        .expect("Iggy broker must be available for integration tests");
    let _responder = bus
        .respond(|env: EventEnvelope<Ping>| async move { Ok::<_, String>(Pong(env.event.0 + 1)) })
        .await
        .unwrap();
    let reply: Pong = bus
        .request_with(
            Ping(41),
            RequestOptions::new().with_timeout(std::time::Duration::from_secs(20)),
        )
        .await
        .unwrap();
    assert_eq!(reply, Pong(42));
    bus.shutdown(std::time::Duration::from_secs(10))
        .await
        .unwrap();
}


// ── Error classification ─────────────────────────────────────────────

#[test]
fn classifies_connection_and_transport_variants() {
    use iggy::prelude::IggyError;
    use r2e_events::EventBusError;
    use r2e_events_iggy::map_iggy_error;

    for error in [
        IggyError::ConnectionClosed,
        IggyError::WebSocketReceiveError,
        IggyError::TaskTimeout,
        IggyError::IoError("socket closed".to_string()),
    ] {
        assert!(matches!(
            map_iggy_error(error),
            EventBusError::Connection(_)
        ));
    }
}

#[test]
fn configuration_errors_are_not_connection_errors() {
    use iggy::prelude::IggyError;
    use r2e_events::EventBusError;
    use r2e_events_iggy::map_iggy_error;

    assert!(matches!(
        map_iggy_error(IggyError::InvalidServerAddress),
        EventBusError::Other(_)
    ));
}
