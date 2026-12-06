//! `MultiplexService` content-type routing, including the grpc-web rejection.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode};
use r2e_grpc::multiplex::{GrpcContentType, MultiplexService, GRPC_WEB_UNSUPPORTED};
use tower::Service;

// --- Test doubles -------------------------------------------------------

/// A one-shot body carrying a fixed payload.
#[derive(Default)]
struct StubBody(Option<Bytes>);

impl http_body::Body for StubBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        Poll::Ready(this.0.take().map(|b| Ok(http_body::Frame::data(b))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_none()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.0.as_ref().map_or(0, |b| b.len() as u64))
    }
}

/// A service that answers every request with a fixed marker payload.
#[derive(Clone)]
struct MarkerService(&'static str);

impl<B: Send + 'static> Service<Request<B>> for MarkerService {
    type Response = Response<StubBody>;
    type Error = Infallible;
    type Future =
        Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: Request<B>) -> Self::Future {
        let marker = self.0;
        Box::pin(async move {
            Ok(Response::new(StubBody(Some(Bytes::from_static(
                marker.as_bytes(),
            )))))
        })
    }
}

fn mux() -> MultiplexService<MarkerService, MarkerService> {
    MultiplexService::new(MarkerService("grpc"), MarkerService("http"))
}

fn request(content_type: Option<&str>) -> Request<StubBody> {
    let mut req = Request::new(StubBody(None));
    *req.uri_mut() = "/pkg.Service/Method".parse().unwrap();
    if let Some(ct) = content_type {
        req.headers_mut().insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_str(ct).unwrap(),
        );
    }
    req
}

/// Drain a body into `Bytes` without pulling in `http-body-util`.
async fn collect<B>(mut body: B) -> Bytes
where
    B: http_body::Body<Data = Bytes> + Unpin,
{
    let mut out = Vec::new();
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        match frame {
            Some(Ok(f)) => {
                if let Ok(data) = f.into_data() {
                    out.extend_from_slice(&data);
                }
            }
            Some(Err(_)) => panic!("body error"),
            None => break,
        }
    }
    Bytes::from(out)
}

// --- content-type classification ---------------------------------------

fn classify(ct: &str) -> GrpcContentType {
    GrpcContentType::classify(&HeaderValue::from_str(ct).unwrap())
}

#[test]
fn classify_recognises_grpc() {
    assert_eq!(classify("application/grpc"), GrpcContentType::Grpc);
    assert_eq!(classify("application/grpc+proto"), GrpcContentType::Grpc);
    assert_eq!(classify("application/grpc+json"), GrpcContentType::Grpc);
    assert_eq!(
        classify("application/grpc; charset=utf-8"),
        GrpcContentType::Grpc
    );
}

#[test]
fn classify_separates_grpc_web() {
    assert_eq!(classify("application/grpc-web"), GrpcContentType::GrpcWeb);
    assert_eq!(
        classify("application/grpc-web+proto"),
        GrpcContentType::GrpcWeb
    );
    assert_eq!(
        classify("application/grpc-web-text"),
        GrpcContentType::GrpcWeb
    );
}

#[test]
fn classify_leaves_everything_else_to_http() {
    assert_eq!(classify("application/json"), GrpcContentType::Other);
    assert_eq!(classify("text/plain"), GrpcContentType::Other);
    // Not gRPC: an unrelated subtype that merely starts with the same bytes.
    assert_eq!(classify("application/grpcfoo"), GrpcContentType::Other);
    // A dash suffix other than `-web` is not grpc-web either.
    assert_eq!(classify("application/grpc-foo"), GrpcContentType::Other);
}

// --- routing ------------------------------------------------------------

#[r2e_core::test]
async fn grpc_content_type_goes_to_the_grpc_service() {
    let resp = mux().call(request(Some("application/grpc"))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(&collect(resp.into_body()).await[..], b"grpc");
}

#[r2e_core::test]
async fn other_content_types_go_to_the_http_service() {
    let resp = mux().call(request(Some("application/json"))).await.unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"http");

    // No content-type at all is an ordinary HTTP request too.
    let resp = mux().call(request(None)).await.unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"http");
}

#[r2e_core::test]
async fn grpc_web_is_rejected_with_415_instead_of_reaching_tonic() {
    for ct in [
        "application/grpc-web",
        "application/grpc-web+proto",
        "application/grpc-web-text",
    ] {
        let resp = mux().call(request(Some(ct))).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type: {ct}"
        );
        assert_eq!(
            resp.headers()
                .get(http::header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap()),
            Some("text/plain; charset=utf-8")
        );
        let body = collect(resp.into_body()).await;
        assert_eq!(body, Bytes::from_static(GRPC_WEB_UNSUPPORTED.as_bytes()));
    }
}

// --- grpc-web arm + preflight routing -----------------------------------

fn preflight() -> Request<StubBody> {
    let mut req = request(None);
    *req.method_mut() = Method::OPTIONS;
    req.headers_mut().insert(
        http::header::ACCESS_CONTROL_REQUEST_HEADERS,
        HeaderValue::from_static("Content-Type, X-Grpc-Web, x-user-agent"),
    );
    req
}

#[r2e_core::test]
async fn grpc_web_content_types_go_to_the_installed_web_arm() {
    let mut mux = mux().with_grpc_web(MarkerService("web"));
    for ct in [
        "application/grpc-web",
        "application/grpc-web+proto",
        "application/grpc-web-text",
    ] {
        let resp = mux.call(request(Some(ct))).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "content-type: {ct}");
        assert_eq!(&collect(resp.into_body()).await[..], b"web", "{ct}");
    }
    // Native gRPC and HTTP are untouched by the extra arm.
    let resp = mux.call(request(Some("application/grpc"))).await.unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"grpc");
    let resp = mux.call(request(Some("application/json"))).await.unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"http");
}

#[r2e_core::test]
async fn grpc_web_preflight_goes_to_the_web_arm_only_when_installed() {
    let resp = mux()
        .with_grpc_web(MarkerService("web"))
        .call(preflight())
        .await
        .unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"web");

    // Without an arm the preflight is an ordinary HTTP request (a `Cors`
    // plugin on the router may answer it), never a 415.
    let resp = mux().call(preflight()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(&collect(resp.into_body()).await[..], b"http");

    // A preflight that does not name `x-grpc-web` is not a grpc-web one.
    let mut req = request(None);
    *req.method_mut() = Method::OPTIONS;
    req.headers_mut().insert(
        http::header::ACCESS_CONTROL_REQUEST_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    let resp = mux()
        .with_grpc_web(MarkerService("web"))
        .call(req)
        .await
        .unwrap();
    assert_eq!(&collect(resp.into_body()).await[..], b"http");
}

// --- body hints ---------------------------------------------------------

/// Assert the size/end-of-stream hints of a one-frame body of `len` bytes,
/// before and after its only frame is polled.
async fn assert_one_frame_hints<B>(mut body: B, len: u64)
where
    B: http_body::Body<Data = Bytes> + Unpin,
{
    assert_eq!(body.size_hint().exact(), Some(len));
    assert!(!body.is_end_stream(), "a frame is still pending");
    let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
    assert!(frame.is_some());
    assert!(body.is_end_stream(), "the only frame was yielded");
    assert_eq!(body.size_hint().exact(), Some(0));
}

#[r2e_core::test]
async fn every_arm_body_forwards_its_size_and_end_of_stream_hints() {
    let mut mux = mux();
    let resp = mux.call(request(Some("application/grpc"))).await.unwrap();
    assert_one_frame_hints(resp.into_body(), 4).await;
    let resp = mux.call(request(Some("application/json"))).await.unwrap();
    assert_one_frame_hints(resp.into_body(), 4).await;
    // The default grpc-web arm's fixed 415 body.
    let resp = mux.call(request(Some("application/grpc-web"))).await.unwrap();
    assert_one_frame_hints(resp.into_body(), GRPC_WEB_UNSUPPORTED.len() as u64).await;
    // An installed grpc-web arm.
    let mut mux = mux.with_grpc_web(MarkerService("web"));
    let resp = mux.call(request(Some("application/grpc-web"))).await.unwrap();
    assert_one_frame_hints(resp.into_body(), 3).await;
}

// --- default grpc-web CORS policy ---------------------------------------

#[cfg(feature = "web")]
#[r2e_core::test]
async fn the_default_grpc_web_cors_policy() {
    use r2e_grpc::multiplex::web::default_cors;
    use tower::Layer;

    let mut svc = default_cors().layer(MarkerService("web"));

    let mut req = preflight();
    req.headers_mut().insert(
        http::header::ORIGIN,
        HeaderValue::from_static("http://app.example"),
    );
    req.headers_mut().insert(
        http::header::ACCESS_CONTROL_REQUEST_METHOD,
        HeaderValue::from_static("POST"),
    );
    let resp = svc.call(req).await.unwrap();
    let h = resp.headers();
    assert_eq!(h["access-control-allow-origin"], "*");
    assert_eq!(h["access-control-max-age"], "86400", "24h preflight cache");
    let methods = h["access-control-allow-methods"].to_str().unwrap();
    assert!(methods.contains("POST") && methods.contains("OPTIONS"), "{methods}");
    assert_eq!(
        h["access-control-allow-headers"],
        "Content-Type, X-Grpc-Web, x-user-agent",
        "the request's headers are mirrored"
    );

    let mut req = request(Some("application/grpc-web"));
    *req.method_mut() = Method::POST;
    req.headers_mut().insert(
        http::header::ORIGIN,
        HeaderValue::from_static("http://app.example"),
    );
    let resp = svc.call(req).await.unwrap();
    let exposed = resp.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .to_owned();
    for name in ["grpc-status", "grpc-message", "grpc-status-details-bin"] {
        assert!(exposed.contains(name), "{name} exposed: {exposed}");
    }
}
