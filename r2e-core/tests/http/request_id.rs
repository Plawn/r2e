use http_body_util::BodyExt;
use r2e_core::builtins::request_id::RequestId;
use r2e_core::http::IntoResponse;

#[test]
fn request_id_display() {
    let id = RequestId("abc-123".into());
    assert_eq!(id.to_string(), "abc-123");
}

#[r2e_core::test]
async fn request_id_into_response() {
    let id = RequestId("test-id".into());
    let resp = id.into_response();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"test-id");
}

// ── Plugin-level: header generation / propagation ─────────────────────────

use r2e_core::builder::AppBuilder;
use r2e_core::builtins::request_id::RequestIdPlugin;
use r2e_core::builtins::Health;
use r2e_core::http::StatusCode;

use crate::support::raw_get_with;

#[r2e_core::test]
async fn request_id_generated() {
    let router = AppBuilder::new()
        .plugin(Health)
        .plugin(RequestIdPlugin)
        .build_state()
        .await
        .build();
    let resp = raw_get_with(router, "/health", &[("accept", "*/*")]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let req_id = resp.headers().get("x-request-id");
    assert!(req_id.is_some(), "response should have X-Request-Id header");
    let val = req_id.unwrap().to_str().unwrap();
    assert!(!val.is_empty());
}

#[r2e_core::test]
async fn request_id_propagated() {
    let router = AppBuilder::new()
        .plugin(Health)
        .plugin(RequestIdPlugin)
        .build_state()
        .await
        .build();
    let resp = raw_get_with(router, "/health", &[("x-request-id", "test-123")]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let req_id = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(req_id, "test-123");
}

#[r2e_core::test]
async fn request_id_extractor_matches_response_header_for_generated_and_propagated_ids() {
    use r2e_core::builtins::HttpTrace;
    use r2e_core::http::extract::FromRequestParts;
    use r2e_core::http::routing::get;
    use r2e_core::http::Routes;

    let routes = Routes::new().route(
        "/id",
        get(|_state, req: r2e_core::http::Request| async move {
            let (mut parts, _body) = req.into_parts();
            let id = RequestId::from_request_parts(&mut parts, &())
                .await
                .unwrap();
            id.0
        }),
    );

    // Works under `RequestIdPlugin` alone.
    let router = AppBuilder::new()
        .plugin(RequestIdPlugin)
        .build_state()
        .await
        .register_routes(routes.clone())
        .build();
    let resp = raw_get_with(router.clone(), "/id", &[("accept", "*/*")]).await;
    let header_id = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, header_id.as_bytes());

    let resp = raw_get_with(router, "/id", &[("x-request-id", "caller-42")]).await;
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"caller-42");

    // Works under `HttpTrace` too without inserting a `RequestId` extension.
    let router = AppBuilder::new()
        .plugin(HttpTrace::default())
        .build_state()
        .await
        .register_routes(routes)
        .build();
    let resp = raw_get_with(router, "/id", &[("accept", "*/*")]).await;
    let header_id = resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, header_id.as_bytes());
}
