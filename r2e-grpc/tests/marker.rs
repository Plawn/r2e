//! `GrpcMarker` as a dependent plugin's handle on the gRPC server (#1661):
//! `add_service` folds a raw tonic service into the served set, `transport`
//! says which transport the application picked.
//!
//! The service is a hand-written stand-in (no `protoc` needed) that answers
//! every call with its own tag in a header, so a test can tell which service
//! a path reached. The socket-level proof lives in
//! `examples/example-grpc/tests/grpc_plugin_services.rs`.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use r2e_core::http::{Body, Request, Routes};
use r2e_core::plugin::{PluginBuildContext, PluginBuildError};
use r2e_core::{AppBuilder, Plugin};
use r2e_grpc::{DuplicateService, GrpcMarker, GrpcServer, GrpcTransport};
use tower::{Service, ServiceExt};

// ── Stand-in tonic services ─────────────────────────────────────────────

#[derive(Clone)]
struct Tagged<const N: usize>(&'static str);

const NAMES: [&str; 2] = ["pkg.Alpha", "pkg.Beta"];

impl<const N: usize> tonic::server::NamedService for Tagged<N> {
    const NAME: &'static str = NAMES[N];
}

impl<const N: usize> Service<http::Request<tonic::body::Body>> for Tagged<N> {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: http::Request<tonic::body::Body>) -> Self::Future {
        let tag = self.0;
        Box::pin(async move {
            let mut response = http::Response::new(tonic::body::Body::empty());
            response
                .headers_mut()
                .insert("x-served-by", http::HeaderValue::from_static(tag));
            Ok(response)
        })
    }
}

type Alpha = Tagged<0>;
type Beta = Tagged<1>;

// ── A plugin that hands its marker to the test ──────────────────────────

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Option<GrpcMarker>>>);

impl Captured {
    fn marker(&self) -> GrpcMarker {
        self.0.lock().unwrap().clone().expect("the plugin was built")
    }
}

struct Capture(Captured);

impl Plugin for Capture {
    type Provided = ();
    type Deps = (GrpcMarker,);
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        (grpc,): Self::Deps,
        _config: Option<Self::Config>,
        _ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        grpc.add_service(Alpha::NAME_, None, |routes| routes.add_service(Tagged::<0>("alpha")))?;
        *self.0 .0.lock().unwrap() = Some(grpc);
        Ok(())
    }
}

impl<const N: usize> Tagged<N> {
    const NAME_: &'static str = <Self as tonic::server::NamedService>::NAME;
}

/// Which service answers a gRPC call to `path` on the app's router — `None`
/// when nothing is mounted there.
async fn served_by(router: &Routes, path: &str) -> Option<String> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/grpc")
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    response
        .headers()
        .get("x-served-by")
        .map(|v| v.to_str().unwrap().to_owned())
}

// ── Tests ───────────────────────────────────────────────────────────────

#[r2e_core::test]
async fn the_marker_reports_the_multiplexed_transport() {
    let captured = Captured::default();
    let _app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(Capture(captured.clone()))
        .build_state()
        .await;
    assert_eq!(*captured.marker().transport(), GrpcTransport::Multiplexed);
}

#[r2e_core::test]
async fn the_marker_reports_the_separate_port_and_its_address() {
    let captured = Captured::default();
    // Installed after its dependent: the build order follows `Deps`.
    let _app = AppBuilder::new()
        .plugin(Capture(captured.clone()))
        .plugin(GrpcServer::on_port("127.0.0.1:0"))
        .build_state()
        .await;
    assert_eq!(
        *captured.marker().transport(),
        GrpcTransport::SeparatePort("127.0.0.1:0".to_string())
    );
}

#[r2e_core::test]
async fn an_added_service_is_part_of_the_served_set() {
    let captured = Captured::default();
    let app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(Capture(captured.clone()))
        .build_state()
        .await;
    let marker = captured.marker();
    marker
        .add_service(Beta::NAME_, None, |routes| routes.add_service(Tagged::<1>("beta")))
        .expect("pkg.Beta is new");

    let (_, names) = marker.served_routes().expect("two services");
    assert_eq!(names, ["pkg.Alpha", "pkg.Beta"]);

    // The multiplexer takes both at `build()`.
    let router = app.build();
    assert_eq!(served_by(&router, "/pkg.Alpha/Call").await.as_deref(), Some("alpha"));
    assert_eq!(served_by(&router, "/pkg.Beta/Call").await.as_deref(), Some("beta"));
    assert_eq!(served_by(&router, "/pkg.Gamma/Call").await, None);
}

#[r2e_core::test]
async fn a_duplicate_name_is_refused_without_side_effect() {
    let captured = Captured::default();
    let app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(Capture(captured.clone()))
        .build_state()
        .await;
    let marker = captured.marker();

    let mut ran = false;
    let err = marker
        .add_service(Alpha::NAME_, None, |routes| {
            ran = true;
            routes.add_service(Tagged::<0>("impostor"))
        })
        .unwrap_err();
    assert_eq!(err, DuplicateService { name: "pkg.Alpha" });
    assert!(!ran, "the closure of a refused registration never runs");

    let (_, names) = marker.served_routes().unwrap();
    assert_eq!(names, ["pkg.Alpha"]);
    let router = app.build();
    assert_eq!(served_by(&router, "/pkg.Alpha/Call").await.as_deref(), Some("alpha"));
}

#[r2e_core::test]
async fn a_service_can_be_nested_under_a_path_prefix() {
    let captured = Captured::default();
    let app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(Capture(captured.clone()))
        .build_state()
        .await;
    captured
        .marker()
        .add_service(Beta::NAME_, None, |routes| {
            let nested = tonic::service::Routes::new(Tagged::<1>("beta")).into_axum_router();
            routes.into_axum_router().nest("/acme", nested).into()
        })
        .unwrap();

    let router = app.build();
    assert_eq!(served_by(&router, "/acme/pkg.Beta/Call").await.as_deref(), Some("beta"));
    assert_eq!(served_by(&router, "/pkg.Beta/Call").await, None, "not at the root");
    assert_eq!(served_by(&router, "/pkg.Alpha/Call").await.as_deref(), Some("alpha"));
}

#[r2e_core::test]
async fn a_service_added_after_the_transport_took_its_services_is_not_served() {
    let captured = Captured::default();
    let app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(Capture(captured.clone()))
        .build_state()
        .await;
    let marker = captured.marker();
    let router = app.build(); // the multiplexer drains here

    // Too late: accepted (the name is recorded) but warned about, not served.
    marker
        .add_service(Beta::NAME_, None, |routes| routes.add_service(Tagged::<1>("beta")))
        .unwrap();
    assert_eq!(served_by(&router, "/pkg.Beta/Call").await, None);
    let (_, names) = marker.served_routes().unwrap();
    assert_eq!(names, ["pkg.Alpha"], "what is served, not what was asked");
    assert_eq!(
        marker.add_service(Beta::NAME_, None, |routes| routes),
        Err(DuplicateService { name: "pkg.Beta" })
    );
}
