//! `Routes::has_custom_fallback`: reading the backend's private "default
//! fallback" bit, the thing R2E needs to install its framework 404 without
//! stepping on a fallback the app (or a plugin) installed.

use r2e_http::routing::{get, Routes};

fn with_routes<S: Clone + Send + Sync + 'static>() -> Routes<S> {
    Routes::new()
        .route("/a", get(|_, _| async { "a" }))
        .route("/b/{id}", get(|_, _| async { "b" }))
}

#[test]
fn a_fresh_router_has_the_default_fallback() {
    assert!(!Routes::<()>::new().has_custom_fallback());
    assert!(!with_routes::<()>().has_custom_fallback());
}

#[test]
fn fallback_and_fallback_service_are_detected() {
    let r = with_routes::<()>().fallback(|_, _| async { "nope" });
    assert!(r.has_custom_fallback());

    let r = Routes::<()>::new().fallback_service(with_routes::<()>());
    assert!(r.has_custom_fallback());
}

#[test]
fn the_bit_survives_state_layers_and_merges() {
    let custom = with_routes::<u8>().fallback(|_, _| async { "nope" });
    let custom = custom.with_state(1u8);
    assert!(custom.has_custom_fallback());

    let layered = custom.clone().layer(tower::layer::util::Identity::new());
    assert!(layered.has_custom_fallback());

    // Merging a custom-fallback router into a default one carries it over.
    let merged = Routes::<()>::new()
        .route("/z", get(|_, _| async { "z" }))
        .merge(custom);
    assert!(merged.has_custom_fallback());

    // Merging two default-fallback routers stays default.
    let merged = with_routes::<()>().merge(Routes::new().route("/z", get(|_, _| async { "z" })));
    assert!(!merged.has_custom_fallback());
}

#[test]
fn a_nested_fallback_does_not_count_as_the_top_level_one() {
    // The backend scopes a nested tree's fallback under its prefix and leaves
    // the parent's default fallback in place — the framework 404 still has a
    // slot.
    let nested = with_routes::<()>().fallback(|_, _| async { "nested" });
    let r = Routes::<()>::new().nest("/api", nested);
    assert!(!r.has_custom_fallback());
}

#[test]
fn a_path_spelling_the_field_name_does_not_fool_the_check() {
    let r = Routes::<()>::new().route(
        "/weird, default_fallback: false, catch_all_fallback: Default(Route)",
        get(|_, _| async { "" }),
    );
    assert!(!r.has_custom_fallback());
}

// ── Building blocks keep the routes they wrap ──────────────────────────────

mod serving {
    use std::convert::Infallible;

    use http_body_util::BodyExt;
    use r2e_http::middleware::Next;
    use r2e_http::routing::{get, on, Methods, Routes};
    use r2e_http::{Body, Request, StatusCode};
    use tower::ServiceExt;

    async fn send(routes: Routes<()>, method: &str, path: &str) -> (StatusCode, String) {
        let request = http::Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let response = routes.oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn on_serves_every_method_of_the_set() {
        let routes =
            Routes::new().route("/m", on(Methods::GET | Methods::POST, |_, _| async { "m" }));
        assert_eq!(
            send(routes.clone(), "POST", "/m").await,
            (StatusCode::OK, "m".into())
        );
        assert_eq!(
            send(routes.clone(), "GET", "/m").await,
            (StatusCode::OK, "m".into())
        );
        assert_eq!(
            send(routes, "PUT", "/m").await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[tokio::test]
    async fn route_service_mounts_the_service_next_to_the_routes() {
        let service = tower::service_fn(|_: Request| async { Ok::<_, Infallible>("svc") });
        let routes = Routes::new()
            .route("/a", get(|_, _| async { "a" }))
            .route_service("/svc", service);
        assert_eq!(
            send(routes.clone(), "GET", "/svc").await,
            (StatusCode::OK, "svc".into())
        );
        assert_eq!(
            send(routes, "GET", "/a").await,
            (StatusCode::OK, "a".into())
        );
    }

    #[tokio::test]
    async fn route_layer_keeps_the_routes() {
        let routes = Routes::new()
            .route("/a", get(|_, _| async { "a" }))
            .route_layer(tower::layer::util::Identity::new());
        assert_eq!(
            send(routes, "GET", "/a").await,
            (StatusCode::OK, "a".into())
        );
    }

    #[tokio::test]
    async fn middleware_with_state_sees_its_state() {
        let routes = Routes::new()
            .route("/a", get(|_, _| async { "a" }))
            .middleware_fn_with_state(
                "tag",
                |tag: &'static str, req: Request, next: Next| async move {
                    let mut response = next.run(req).await;
                    response
                        .headers_mut()
                        .insert("x-tag", http::HeaderValue::from_static(tag));
                    response
                },
            );
        let request = http::Request::builder()
            .uri("/a")
            .body(Body::empty())
            .unwrap();
        let response = routes.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-tag"], "tag");
    }

    #[tokio::test]
    async fn a_method_router_converts_to_the_backend_and_still_serves() {
        let backend = axum::Router::new().route(
            "/x",
            r2e_http::axum_compat::into_method_router(get(|_, _| async { "x" })),
        );
        let routes: Routes<()> = r2e_http::axum_compat::from_router(backend);
        assert_eq!(
            send(routes, "GET", "/x").await,
            (StatusCode::OK, "x".into())
        );
    }

    #[tokio::test]
    async fn the_permissive_cors_layer_allows_any_origin() {
        let routes = Routes::new()
            .route("/a", get(|_, _| async { "a" }))
            .layer(r2e_http::layers::default_cors());
        let request = http::Request::builder()
            .uri("/a")
            .header("origin", "https://anywhere.example")
            .body(Body::empty())
            .unwrap();
        let response = routes.oneshot(request).await.unwrap();
        assert_eq!(response.headers()["access-control-allow-origin"], "*");
    }

    #[tokio::test]
    async fn static_json_sets_status_content_type_and_body() {
        let response =
            r2e_http::response::static_json(StatusCode::UNAUTHORIZED, r#"{"error":"no"}"#);
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], br#"{"error":"no"}"#);
    }

    #[test]
    fn serve_options_report_tcp_nodelay() {
        use r2e_http::server::ServeOptions;
        use std::time::Duration;

        let defaults = ServeOptions::new();
        assert!(!defaults.is_tcp_nodelay());
        assert!(defaults.is_http1_keep_alive());
        assert!(!defaults.is_http1_pipeline_flush());
        assert_eq!(defaults.get_http1_header_read_timeout(), None);
        assert!(defaults.is_http2_adaptive_window());
        assert_eq!(defaults.get_http2_max_concurrent_streams(), None);
        assert_eq!(defaults.get_http2_keep_alive_interval(), None);
        assert_eq!(defaults.get_http2_keep_alive_timeout(), None);

        let tuned = ServeOptions::new()
            .tcp_nodelay(true)
            .http1_keep_alive(false)
            .http1_pipeline_flush(true)
            .http1_header_read_timeout(Some(Duration::from_secs(5)))
            .http2_adaptive_window(false)
            .http2_max_concurrent_streams(Some(256))
            .http2_keep_alive_interval(Some(Duration::from_secs(30)))
            .http2_keep_alive_timeout(Some(Duration::from_secs(10)));
        assert!(tuned.is_tcp_nodelay());
        assert!(!tuned.is_http1_keep_alive());
        assert!(tuned.is_http1_pipeline_flush());
        assert_eq!(
            tuned.get_http1_header_read_timeout(),
            Some(Duration::from_secs(5))
        );
        assert!(!tuned.is_http2_adaptive_window());
        assert_eq!(tuned.get_http2_max_concurrent_streams(), Some(256));
        assert_eq!(
            tuned.get_http2_keep_alive_interval(),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            tuned.get_http2_keep_alive_timeout(),
            Some(Duration::from_secs(10))
        );
    }

    #[tokio::test]
    async fn serve_installs_connect_info_and_shuts_down_gracefully() {
        use r2e_http::extract::ConnectInfo;
        use r2e_http::server::{serve, ServeOptions};
        use std::net::SocketAddr;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let routes = Routes::new().route(
            "/peer",
            get(|_: (), req: http::Request<Body>| async move {
                let addr = req
                    .extensions()
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|c| c.0.ip().to_string())
                    .unwrap_or_else(|| "missing".to_string());
                addr
            }),
        );

        let listener = r2e_rt::bind_tcp("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(serve(
            listener,
            routes,
            async move {
                let _ = rx.await;
            },
            ServeOptions::new()
                .tcp_nodelay(true)
                .http1_pipeline_flush(true)
                .http2_max_concurrent_streams(Some(128)),
        ));

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /peer HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let raw = String::from_utf8(buf).unwrap();
        assert!(raw.starts_with("HTTP/1.1 200 OK"), "unexpected response: {raw}");
        assert!(raw.ends_with("127.0.0.1"), "ConnectInfo missing: {raw}");

        let _ = tx.send(());
        server.await.unwrap().unwrap();
    }
}
