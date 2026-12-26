//! The catch-panic layer: what an operator gets when a handler panics.
//!
//! Pins the four things ticket #1017 asked for — a JSON 500, exactly one
//! structured `error` line carrying the request's `request_id`, the panic
//! message on that line, and the application hook fired once — plus the
//! reason the layer moved inside `HttpTrace`: the panicking request must
//! still produce a summary line and a recorded 500 status.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use r2e_core::builder::AppBuilder;
use r2e_core::builtins::http_trace::HttpTrace;
use r2e_core::config::R2eConfig;
use r2e_core::http::routing::get;
use r2e_core::http::{Response, Routes, StatusCode};
use r2e_core::{PanicHook, PanicOrigin};
use tracing::Level;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::Registry;

use crate::fixtures::{Capture, Rec};
use crate::support::{body_string, raw_get_with};

const NO_CONFIG: &str = "server:\n  port: 0\n";

/// `PANIC_TARGET` — spelled out so a rename of the constant is a test failure,
/// not a silent break of every log pipeline filtering on it.
const PANIC_TARGET: &str = "r2e::panic";

fn routes<T: Clone + Send + Sync + 'static>() -> Routes<T> {
    Routes::new()
        .route(
            "/panic/{id}",
            get(|_, _| async {
                panic!("boom");
                #[allow(unreachable_code)]
                ""
            }),
        )
        .route(
            "/panic-string",
            get(|_, _| async {
                panic!("{}", String::from("owned boom"));
                #[allow(unreachable_code)]
                ""
            }),
        )
        .route("/ok", get(|_, _| async { "ok" }))
}

/// `(message, route)` of every hook invocation, in order.
type Reports = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// The panic events of the request just driven.
fn panics(capture: &Capture) -> Vec<Rec> {
    capture
        .events()
        .into_iter()
        .filter(|e| e.target == PANIC_TARGET)
        .collect()
}

/// Build a traced app, optionally with a panic hook, and drive one GET under
/// a fresh thread-local capture.
async fn drive(path: &str, hook: Option<PanicHook>) -> (Capture, Response) {
    let builder = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(NO_CONFIG).expect("valid yaml"))
        .load_config::<()>()
        .plugin(HttpTrace::new());
    let builder = match hook {
        Some(hook) => builder.on_panic(move |report| hook(report)),
        None => builder,
    };
    let router = builder.build_state().await.merge_router(routes()).build();

    let capture = Capture::default();
    let subscriber = Registry::default().with(capture.clone());
    let _guard = tracing::subscriber::set_default(subscriber);
    let response = raw_get_with(router, path, &[]).await;
    (capture, response)
}

#[r2e_core::test(flavor = "current_thread")]
async fn a_panicking_handler_answers_the_json_500_contract() {
    let (_capture, response) = drive("/panic/7", None).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response
            .headers()
            .get(r2e_core::http::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        body_string(response).await,
        r#"{"error":"Internal server error"}"#
    );
}

/// An application envelope: the `HttpError` body plus a marker header, and
/// `Internal` remapped to 503 to show `status_of` governs the panic 500 too.
#[derive(Debug)]
struct Envelope(r2e_core::HttpError);

impl From<r2e_core::Rejection> for Envelope {
    fn from(r: r2e_core::Rejection) -> Self {
        Self(r2e_core::HttpError::from(r))
    }
}

impl r2e_core::http::response::IntoHttpResponse for Envelope {
    fn into_http_response(self) -> Response {
        let mut resp = self.0.into_http_response();
        resp.headers_mut().insert(
            "x-envelope",
            r2e_core::http::header::HeaderValue::from_static("app"),
        );
        resp
    }
}

r2e_core::http::impl_into_response!(Envelope);

impl r2e_core::ErrorSchema for Envelope {
    fn status_of(kind: r2e_core::RejectionKind) -> StatusCode {
        match kind {
            r2e_core::RejectionKind::Internal => StatusCode::SERVICE_UNAVAILABLE,
            k => k.default_status(),
        }
    }

    fn body_schema() -> Option<(String, serde_json::Value)> {
        r2e_core::HttpError::body_schema()
    }
}

#[r2e_core::test(flavor = "current_thread")]
async fn a_panicking_handler_answers_in_the_application_envelope() {
    let router = AppBuilder::new()
        .override_config(R2eConfig::from_yaml_str(NO_CONFIG).expect("valid yaml"))
        .load_config::<()>()
        .error_projection::<Envelope>()
        .build_state()
        .await
        .merge_router(routes())
        .build();

    let response = raw_get_with(router, "/panic/7", &[]).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get("x-envelope")
            .and_then(|v| v.to_str().ok()),
        Some("app")
    );
    assert_eq!(
        body_string(response).await,
        r#"{"error":"Internal server error"}"#
    );
}

#[r2e_core::test(flavor = "current_thread")]
async fn one_error_line_carries_the_request_id_the_message_and_the_route() {
    let (capture, response) = drive("/panic/7", None).await;

    let events = panics(&capture);
    assert_eq!(
        events.len(),
        1,
        "expected exactly one panic event: {events:?}"
    );
    let event = &events[0];
    assert_eq!(event.level, Level::ERROR);
    assert_eq!(event.field("panic_message"), Some("boom"));
    assert_eq!(event.field("route"), Some("/panic/{id}"));

    // The correlation the ticket is about: the line is emitted inside the
    // request span, so it inherits the id echoed back to the client.
    let echoed = response
        .headers()
        .get("x-request-id")
        .expect("echoed request id")
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(capture.request_span().field("request_id"), Some(&*echoed));
}

#[r2e_core::test(flavor = "current_thread")]
async fn an_owned_string_payload_is_downcast_too() {
    let (capture, _response) = drive("/panic-string", None).await;

    let events = panics(&capture);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].field("panic_message"), Some("owned boom"));
}

#[r2e_core::test(flavor = "current_thread")]
async fn the_application_hook_fires_exactly_once_with_the_message_and_route() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen: Reports = Arc::new(Mutex::new(Vec::new()));

    let (calls_h, seen_h) = (Arc::clone(&calls), Arc::clone(&seen));
    let hook: PanicHook = Arc::new(move |report| {
        calls_h.fetch_add(1, Ordering::SeqCst);
        seen_h.lock().unwrap().push((
            report.message().to_owned(),
            report.route().map(str::to_owned),
        ));
    });

    let (_capture, response) = drive("/panic/7", Some(hook)).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[("boom".to_owned(), Some("/panic/{id}".to_owned()))]
    );
}

/// Ticket #1027: the report now says WHERE the panic came from. On the HTTP
/// stack that is `PanicOrigin::Http` carrying the matched route template, and
/// `label()` is that template — the one bounded string a hook can use as a
/// metric label whatever the origin.
#[r2e_core::test(flavor = "current_thread")]
async fn the_report_exposes_the_http_origin_and_label() {
    let seen: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));

    let seen_h = Arc::clone(&seen);
    let hook: PanicHook = Arc::new(move |report| {
        seen_h.lock().unwrap().push((
            report.label().to_owned(),
            matches!(
                report.origin(),
                PanicOrigin::Http {
                    route: Some("/panic/{id}")
                }
            ),
        ));
    });

    let (_capture, response) = drive("/panic/7", Some(hook)).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[("/panic/{id}".to_owned(), true)],
        "one invocation, label = route template, origin = Http with the template"
    );
}

#[r2e_core::test(flavor = "current_thread")]
async fn a_healthy_request_fires_neither_the_hook_nor_a_panic_event() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_h = Arc::clone(&calls);
    let hook: Arc<dyn Fn(&r2e_core::runtime::panic::PanicReport<'_>) + Send + Sync> =
        Arc::new(move |_| {
            calls_h.fetch_add(1, Ordering::SeqCst);
        });

    let (capture, response) = drive("/ok", Some(hook)).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(panics(&capture).is_empty());
}

/// The hook is observability: its own panic must neither change the response
/// nor unwind into the outermost net as a second, routeless panic.
#[r2e_core::test(flavor = "current_thread")]
async fn a_panicking_hook_is_contained_and_the_500_is_unchanged() {
    let hook: PanicHook = Arc::new(|_| panic!("hook exploded"));

    let (capture, response) = drive("/panic/7", Some(hook)).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body_string(response).await,
        r#"{"error":"Internal server error"}"#
    );
    let events = panics(&capture);
    assert_eq!(events.len(), 2, "handler line + hook line: {events:?}");
    assert_eq!(events[0].field("panic_message"), Some("boom"));
    assert_eq!(events[1].field("panic_message"), Some("hook exploded"));
    assert_eq!(events[1].field("route"), Some("/panic/{id}"));
    assert_eq!(
        capture.summaries().len(),
        1,
        "no second panic reached the outer net"
    );
}

/// The whole reason the layer moved *below* `HttpTrace`: the unwind used to
/// cross it, so a panicking request produced no summary line and no recorded
/// status — nothing to build a 5xx alert on.
#[r2e_core::test(flavor = "current_thread")]
async fn the_panic_still_travels_the_instrumented_response_path() {
    let (capture, response) = drive("/panic/7", None).await;

    assert!(response.headers().contains_key("x-request-id"));
    assert_eq!(capture.request_span().field("status"), Some("500"));

    let summaries = capture.summaries();
    assert_eq!(
        summaries.len(),
        1,
        "expected one summary line: {summaries:?}"
    );
    assert_eq!(summaries[0].level, Level::ERROR);
    assert_eq!(summaries[0].field("status"), Some("500"));
}

/// `route_label()` is the matched template on the HTTP stack — the bounded
/// metric label a panic counter shares with the RED series.
#[r2e_core::test(flavor = "current_thread")]
async fn the_report_route_label_is_the_matched_template() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_h = Arc::clone(&seen);
    let hook: PanicHook = Arc::new(move |report| {
        seen_h.lock().unwrap().push(report.route_label().to_owned());
    });

    let (_capture, response) = drive("/panic/7", Some(hook)).await;

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(seen.lock().unwrap().as_slice(), ["/panic/{id}"]);
}

/// RT-3: `CatchPanicFuture` boxes its cold synchronous-unwind `Response` and
/// shares `hook` + `projector` in a single `Arc` so the future stays compact
/// across both install slots.
#[test]
fn catch_panic_future_does_not_embed_response_inline() {
    let future_overhead =
        std::mem::size_of::<r2e_core::runtime::panic::CatchPanicFuture<()>>();
    let response_size = std::mem::size_of::<Response>();
    assert!(
        future_overhead < response_size,
        "CatchPanicFuture<()> ({future_overhead} B) should stay smaller than Response ({response_size} B)"
    );
}

#[r2e_core::test(flavor = "current_thread")]
async fn a_synchronous_unwind_in_service_call_returns_500() {
    use tower::{Layer, ServiceExt};

    let svc = r2e_core::runtime::panic::CatchPanicLayer::new().layer(tower::service_fn(
        |_req: r2e_core::http::Request| -> std::future::Ready<Result<Response, std::convert::Infallible>> {
            panic!("sync boom");
        },
    ));
    let req = r2e_core::http::Request::builder()
        .uri("/sync")
        .body(r2e_core::http::Body::empty())
        .unwrap();
    let response = svc.oneshot(req).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        body_string(response).await,
        r#"{"error":"Internal server error"}"#
    );
}
