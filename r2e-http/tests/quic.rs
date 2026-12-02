#![cfg(feature = "quic")]
#![expect(
    clippy::disallowed_methods,
    reason = "r2e-http sits below r2e-core and cannot call rt::spawn"
)]

use std::sync::Arc;

use r2e_http::quic;

fn generate_test_certs() -> (Vec<u8>, Vec<u8>) {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert_pem = certified.cert.pem().into_bytes();
    let key_pem = certified.signing_key.serialize_pem().into_bytes();
    (cert_pem, key_pem)
}

fn make_client_endpoint(cert_pem: &[u8], alpn: &[&[u8]]) -> quinn::Endpoint {
    let certs: Vec<_> = rustls_pemfile::certs(&mut &*cert_pem)
        .collect::<Result<_, _>>()
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for cert in &certs {
        roots.add(cert.clone()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls_config.alpn_protocols = alpn.iter().map(|a| a.to_vec()).collect();
    let quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config).unwrap();
    let client_config = quinn::ClientConfig::new(Arc::new(quic_config));
    let mut endpoint = quinn::Endpoint::client("0.0.0.0:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config);
    endpoint
}

#[tokio::test]
async fn serve_h3_round_trip() {
    let _ = tracing_subscriber::fmt::try_init();

    let (cert_pem, key_pem) = generate_test_certs();
    let server_config = quic::build_server_config(&cert_pem, &key_pem).unwrap();

    let router =
        r2e_http::Routes::new().route("/ping", r2e_http::routing::get(|_: (), _| async { "pong" }));

    let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let server_addr = endpoint.local_addr().unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        quic::serve_h3_with_endpoint(router, endpoint, async {
            shutdown_rx.await.ok();
        })
        .await
        .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let client = make_client_endpoint(&cert_pem, &[b"h3"]);
    let conn = client
        .connect(server_addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    let h3_conn = h3_quinn::Connection::new(conn);
    let (mut driver, mut send_request) = h3::client::new(h3_conn).await.unwrap();

    let driver_handle = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let req = http::Request::get("https://localhost/ping")
        .body(())
        .unwrap();
    let mut resp_stream = send_request.send_request(req).await.unwrap();
    resp_stream.finish().await.unwrap();

    let resp = resp_stream.recv_response().await.unwrap();
    assert_eq!(resp.status(), http::StatusCode::OK);

    let mut body = Vec::new();
    while let Some(chunk) = resp_stream.recv_data().await.unwrap() {
        use bytes::Buf;
        body.extend_from_slice(chunk.chunk());
    }
    assert_eq!(body, b"pong");

    let _ = shutdown_tx.send(());
    drop(driver_handle);
    client.close(0u32.into(), b"done");
    server_handle.await.unwrap();
}

#[tokio::test]
async fn serve_h3_post_body_streaming() {
    let _ = tracing_subscriber::fmt::try_init();

    let (cert_pem, key_pem) = generate_test_certs();
    let server_config = quic::build_server_config(&cert_pem, &key_pem).unwrap();

    let router = r2e_http::Routes::new().route(
        "/echo",
        r2e_http::routing::post(|_: (), req: r2e_http::Request| async move {
            use http_body_util::BodyExt as _;
            req.into_body().collect().await.unwrap().to_bytes()
        }),
    );

    let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let server_addr = endpoint.local_addr().unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        quic::serve_h3_with_endpoint(router, endpoint, async {
            shutdown_rx.await.ok();
        })
        .await
        .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let client = make_client_endpoint(&cert_pem, &[b"h3"]);
    let conn = client
        .connect(server_addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    let h3_conn = h3_quinn::Connection::new(conn);
    let (mut driver, mut send_request) = h3::client::new(h3_conn).await.unwrap();

    let driver_handle = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let payload = b"hello from the client body";
    let req = http::Request::post("https://localhost/echo")
        .body(())
        .unwrap();
    let mut resp_stream = send_request.send_request(req).await.unwrap();
    resp_stream
        .send_data(bytes::Bytes::from_static(payload))
        .await
        .unwrap();
    resp_stream.finish().await.unwrap();

    let resp = resp_stream.recv_response().await.unwrap();
    assert_eq!(resp.status(), http::StatusCode::OK);

    let mut body = Vec::new();
    while let Some(chunk) = resp_stream.recv_data().await.unwrap() {
        use bytes::Buf;
        body.extend_from_slice(chunk.chunk());
    }
    assert_eq!(body, payload);

    let _ = shutdown_tx.send(());
    drop(driver_handle);
    client.close(0u32.into(), b"done");
    server_handle.await.unwrap();
}

#[tokio::test]
async fn serve_h3_payload_too_large() {
    let _ = tracing_subscriber::fmt::try_init();

    let (cert_pem, key_pem) = generate_test_certs();
    let server_config = quic::build_server_config(&cert_pem, &key_pem).unwrap();

    let router = r2e_http::Routes::new().route(
        "/upload",
        r2e_http::routing::post(|_: (), req: r2e_http::Request| async move {
            use http_body_util::BodyExt as _;
            req.into_body().collect().await.unwrap().to_bytes()
        }),
    );

    let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let server_addr = endpoint.local_addr().unwrap();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        quic::serve_h3_with_endpoint(router, endpoint, async {
            shutdown_rx.await.ok();
        })
        .await
        .unwrap();
    });

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let client = make_client_endpoint(&cert_pem, &[b"h3"]);
    let conn = client
        .connect(server_addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    let h3_conn = h3_quinn::Connection::new(conn);
    let (mut driver, mut send_request) = h3::client::new(h3_conn).await.unwrap();

    let driver_handle = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    // Send Content-Length that exceeds DEFAULT_MAX_BODY_SIZE (2 MiB).
    // The server should reject with 413 via the Content-Length pre-check.
    let req = http::Request::post("https://localhost/upload")
        .header(
            "content-length",
            (quic::DEFAULT_MAX_BODY_SIZE + 1).to_string(),
        )
        .body(())
        .unwrap();
    let mut resp_stream = send_request.send_request(req).await.unwrap();
    resp_stream.finish().await.unwrap();

    let resp = resp_stream.recv_response().await.unwrap();
    assert_eq!(resp.status(), http::StatusCode::PAYLOAD_TOO_LARGE);

    let _ = shutdown_tx.send(());
    drop(driver_handle);
    client.close(0u32.into(), b"done");
    server_handle.await.unwrap();
}

#[tokio::test]
async fn raw_quic_bidirectional_stream() {
    let _ = tracing_subscriber::fmt::try_init();

    let (cert_pem, key_pem) = generate_test_certs();
    let server_config =
        quic::build_server_config_with_alpn(&cert_pem, &key_pem, vec![b"test-proto".to_vec()])
            .unwrap();

    let endpoint = quic::QuicEndpoint::bind("127.0.0.1:0".parse().unwrap(), server_config).unwrap();
    let server_addr = endpoint.local_addr().unwrap();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let server_handle = tokio::spawn(async move {
        let incoming = endpoint.accept().await.unwrap();
        let conn = quic::QuicConnection::new(incoming.await.unwrap());
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();

        let mut buf = vec![0u8; 64];
        let n = recv.read(&mut buf).await.unwrap().unwrap();
        send.write_all(&buf[..n]).await.unwrap();
        send.finish().unwrap();

        // Wait for client to finish reading before closing
        let _ = done_rx.await;
        endpoint.close(b"done");
        endpoint.wait_idle().await;
    });

    let client = make_client_endpoint(&cert_pem, &[b"test-proto"]);
    let conn = client
        .connect(server_addr, "localhost")
        .unwrap()
        .await
        .unwrap();

    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"hello quic").await.unwrap();
    send.finish().unwrap();

    let response = recv.read_to_end(1024).await.unwrap();
    assert_eq!(response, b"hello quic");

    let _ = done_tx.send(());
    conn.close(0u32.into(), b"done");
    client.close(0u32.into(), b"done");
    server_handle.await.unwrap();
}

// ── Helpers for the body-limit and lifecycle tests ─────────────────────────

const LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Serve `router` over HTTP/3 on a fresh port; returns the address, the
/// certificate and a future that shuts the server down and joins it.
async fn spawn_h3(
    router: r2e_http::Routes,
) -> (
    std::net::SocketAddr,
    Vec<u8>,
    impl std::future::Future<Output = ()>,
) {
    let (cert_pem, key_pem) = generate_test_certs();
    let server_config = quic::build_server_config(&cert_pem, &key_pem).unwrap();
    let endpoint = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        quic::serve_h3_with_endpoint(router, endpoint, async {
            shutdown_rx.await.ok();
        })
        .await
        .unwrap();
    });
    let stop = async move {
        let _ = shutdown_tx.send(());
        handle.await.unwrap();
    };
    (addr, cert_pem, stop)
}

fn echo_router() -> r2e_http::Routes {
    r2e_http::Routes::new().route(
        "/echo",
        r2e_http::routing::post(|_: (), req: r2e_http::Request| async move {
            use http_body_util::BodyExt as _;
            match req.into_body().collect().await {
                Ok(body) => body.to_bytes(),
                Err(_) => bytes::Bytes::new(),
            }
        }),
    )
}

/// POST `chunks` to `/echo` (with an optional `content-length`), return the
/// status and the response body length.
async fn post_chunks(
    addr: std::net::SocketAddr,
    cert_pem: &[u8],
    content_length: Option<usize>,
    chunks: Vec<bytes::Bytes>,
) -> (http::StatusCode, usize) {
    let client = make_client_endpoint(cert_pem, &[b"h3"]);
    let conn = client.connect(addr, "localhost").unwrap().await.unwrap();
    let (mut driver, mut send_request) = h3::client::new(h3_quinn::Connection::new(conn))
        .await
        .unwrap();
    let driver_handle = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let mut req = http::Request::post("https://localhost/echo");
    if let Some(len) = content_length {
        req = req.header("content-length", len.to_string());
    }
    let stream = send_request
        .send_request(req.body(()).unwrap())
        .await
        .unwrap();
    let (mut send, mut recv) = stream.split();
    // The server may stop reading (413) before the whole body is sent.
    let sender = tokio::spawn(async move {
        for chunk in chunks {
            if send.send_data(chunk).await.is_err() {
                return;
            }
        }
        let _ = send.finish().await;
    });

    let resp = recv.recv_response().await.unwrap();
    let mut len = 0;
    while let Ok(Some(chunk)) = recv.recv_data().await {
        use bytes::Buf;
        len += chunk.remaining();
    }
    sender.abort();
    drop(driver_handle);
    client.close(0u32.into(), b"done");
    (resp.status(), len)
}

#[test]
fn the_body_limit_is_two_mebibytes() {
    assert_eq!(quic::DEFAULT_MAX_BODY_SIZE, 2_097_152);
}

#[test]
fn quic_errors_expose_their_source() {
    use std::error::Error as _;
    let io = quic::QuicError::from(std::io::Error::other("boom"));
    assert_eq!(io.source().unwrap().to_string(), "boom");
    assert!(quic::QuicError::Tls("bad pem".into()).source().is_none());
}

#[tokio::test]
async fn serve_h3_reports_an_address_in_use() {
    let (cert_pem, key_pem) = generate_test_certs();
    let server_config = quic::build_server_config(&cert_pem, &key_pem).unwrap();
    let taken = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let result = tokio::time::timeout(
        LIMIT,
        quic::serve_h3(r2e_http::Routes::new(), addr, server_config, async {}),
    )
    .await
    .expect("serve_h3 must fail fast on a taken address");
    assert!(matches!(result, Err(quic::QuicError::Io(_))), "{result:?}");
}

#[tokio::test]
async fn a_content_length_at_the_limit_is_accepted() {
    let (addr, cert_pem, stop) = spawn_h3(echo_router()).await;
    let (status, len) = tokio::time::timeout(
        LIMIT,
        post_chunks(
            addr,
            &cert_pem,
            Some(quic::DEFAULT_MAX_BODY_SIZE),
            vec![bytes::Bytes::from_static(b"x")],
        ),
    )
    .await
    .unwrap();
    assert_eq!((status, len), (http::StatusCode::OK, 1));
    stop.await;
}

#[tokio::test]
async fn a_streamed_body_over_the_limit_is_rejected() {
    // No content-length: only the running total can catch it. Chunk sizes
    // that never sum to exactly the limit.
    let (addr, cert_pem, stop) = spawn_h3(echo_router()).await;
    let chunks = (0..3)
        .map(|_| bytes::Bytes::from(vec![b'a'; 1_000_000]))
        .collect();
    let (status, _) = tokio::time::timeout(LIMIT, post_chunks(addr, &cert_pem, None, chunks))
        .await
        .unwrap();
    assert_eq!(status, http::StatusCode::PAYLOAD_TOO_LARGE);
    stop.await;
}

#[tokio::test]
async fn a_streamed_body_at_the_limit_is_accepted() {
    let (addr, cert_pem, stop) = spawn_h3(echo_router()).await;
    let chunks = vec![bytes::Bytes::from(vec![b'a'; quic::DEFAULT_MAX_BODY_SIZE])];
    let (status, len) = tokio::time::timeout(LIMIT, post_chunks(addr, &cert_pem, None, chunks))
        .await
        .unwrap();
    assert_eq!(
        (status, len),
        (http::StatusCode::OK, quic::DEFAULT_MAX_BODY_SIZE)
    );
    stop.await;
}

#[tokio::test]
async fn alt_svc_is_added_to_every_response() {
    use tower::ServiceExt as _;
    let routes =
        r2e_http::Routes::new().route("/a", r2e_http::routing::get(|_: (), _| async { "a" }));
    let routes = quic::apply_alt_svc(routes, 4433, 60);
    let req = http::Request::get("/a")
        .body(r2e_http::Body::empty())
        .unwrap();
    let resp = routes.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), http::StatusCode::OK);
    assert_eq!(resp.headers()["alt-svc"], "h3=\":4433\"; ma=60");
}

/// A raw endpoint plus one established client connection to it.
async fn raw_pair() -> (
    quic::QuicEndpoint,
    quinn::Endpoint,
    quinn::Connection,
    quinn::Connection,
) {
    let (cert_pem, key_pem) = generate_test_certs();
    let server_config =
        quic::build_server_config_with_alpn(&cert_pem, &key_pem, vec![b"test-proto".to_vec()])
            .unwrap();
    let endpoint = quic::QuicEndpoint::bind("127.0.0.1:0".parse().unwrap(), server_config).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let client = make_client_endpoint(&cert_pem, &[b"test-proto"]);
    let connecting = client.connect(addr, "localhost").unwrap();
    // Both handshake halves must be driven at once.
    let (server_conn, client_conn) = tokio::join!(
        async { endpoint.accept().await.unwrap().await.unwrap() },
        connecting
    );
    (endpoint, client, client_conn.unwrap(), server_conn)
}

#[tokio::test]
async fn closing_the_endpoint_stops_accepting_and_drains() {
    let (endpoint, client, client_conn, _server_conn) = raw_pair().await;
    assert_eq!(endpoint.inner().open_connections(), 1);
    endpoint.close(b"bye");
    let next = tokio::time::timeout(LIMIT, endpoint.accept())
        .await
        .expect("a closed endpoint accepts nothing");
    assert!(next.is_none());
    tokio::time::timeout(LIMIT, endpoint.wait_idle())
        .await
        .unwrap();
    assert_eq!(endpoint.inner().open_connections(), 0);
    drop(client_conn);
    client.close(0u32.into(), b"done");
}

#[tokio::test]
async fn closing_a_connection_reaches_the_peer() {
    let (endpoint, client, client_conn, server_conn) = raw_pair().await;
    let conn = quic::QuicConnection::new(server_conn);
    conn.close(7, b"bye");
    let reason = tokio::time::timeout(LIMIT, client_conn.closed())
        .await
        .expect("the peer sees the close");
    match reason {
        quinn::ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.error_code, quinn::VarInt::from_u32(7));
            assert_eq!(&close.reason[..], b"bye");
        }
        other => panic!("unexpected close reason: {other:?}"),
    }
    client.close(0u32.into(), b"done");
    endpoint.close(b"done");
}
