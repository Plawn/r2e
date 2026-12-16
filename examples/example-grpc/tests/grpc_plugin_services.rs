//! A plugin that depends on `GrpcMarker` adds an already-built tonic service
//! to the application's gRPC server (`GrpcMarker::add_service`, task #1661):
//! served on both transports, from `build` or from an `after_routes` effect,
//! in either plugin install order, next to the app's own `#[grpc_routes]`
//! services — optionally under a path prefix — and visible to `app.grpc()`.

mod common;

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use common::{connect_channel, free_port, stop_and_await_clean};
use example_grpc::proto;
use example_grpc::proto::greeter::greeter_client::GreeterClient;
use example_grpc::proto::greeter::greeter_server::{Greeter, GreeterServer};
use example_grpc::proto::greeter::{HelloReply, HelloRequest};
use example_grpc::proto::ticker::ticker_client::TickerClient;
use example_grpc::proto::ticker::{Tick, WatchRequest};
use r2e::prelude::*;
use r2e::r2e_grpc::{AppBuilderGrpcExt, DuplicateService, GrpcMarker, GrpcServer, GrpcTransport};
use r2e::rt::stream::StreamExt;
use r2e::{Plugin, PluginBuildContext, PluginBuildError};
use r2e_test::TestApp;
use tonic::server::NamedService;
use tonic::service::Routes;

// ── The raw tonic service a plugin brings ───────────────────────────────

/// A hand-written tonic service: no `#[grpc_routes]`, no bean graph.
#[derive(Clone)]
struct RawGreeter(&'static str);

#[tonic::async_trait]
impl Greeter for RawGreeter {
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Ok(tonic::Response::new(HelloReply {
            message: format!("{} {}", self.0, request.get_ref().name),
        }))
    }

    async fn say_hello_admin(
        &self,
        _request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Err(tonic::Status::unimplemented("not in this test"))
    }
}

const GREETER: &str = <GreeterServer<RawGreeter> as NamedService>::NAME;

// ── The app's own service, registered the usual way ─────────────────────

#[controller]
pub struct AppTicker {}

#[grpc_routes(proto::ticker::ticker_server::Ticker)]
impl AppTicker {
    type WatchStream =
        Pin<Box<dyn r2e::rt::stream::Stream<Item = Result<Tick, tonic::Status>> + Send>>;

    async fn watch(
        &self,
        request: tonic::Request<WatchRequest>,
    ) -> Result<tonic::Response<Self::WatchStream>, tonic::Status> {
        let ticks = (1..=request.get_ref().count).map(|seq| {
            Ok(Tick {
                seq,
                subject: "app".into(),
            })
        });
        let stream: Self::WatchStream = Box::pin(r2e::rt::stream::iter(ticks));
        Ok(tonic::Response::new(stream))
    }
}

#[controller(path = "/ping")]
pub struct PingController;

#[routes]
impl PingController {
    #[get("/")]
    async fn ping(&self) -> &'static str {
        "pong"
    }
}

// ── The plugin under test ───────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum Stage {
    Build,
    AfterRoutes,
}

/// What the plugin observed, for the test to read back.
#[derive(Clone, Default)]
struct Seen {
    transport: Arc<Mutex<Option<GrpcTransport>>>,
    duplicate: Arc<Mutex<Option<Result<(), DuplicateService>>>>,
    duplicate_add_ran: Arc<Mutex<bool>>,
}

/// Adds `RawGreeter` to the host's gRPC server.
struct RawServices {
    stage: Stage,
    prefix: Option<&'static str>,
    /// Register the same name a second time and record the outcome.
    also_duplicate: bool,
    seen: Seen,
}

impl RawServices {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            prefix: None,
            also_duplicate: false,
            seen: Seen::default(),
        }
    }
}

fn add_greeter(grpc: &GrpcMarker, prefix: Option<&'static str>) -> Result<(), DuplicateService> {
    grpc.add_service(GREETER, None, move |routes| {
        let service = GreeterServer::new(RawGreeter("raw"));
        match prefix {
            None => routes.add_service(service),
            // A nested router: `/{prefix}/greeter.Greeter/<Method>`.
            Some(prefix) => {
                let nested = Routes::new(service).into_axum_router();
                routes.into_axum_router().nest(prefix, nested).into()
            }
        }
    })
}

impl Plugin for RawServices {
    type Provided = ();
    type Deps = (GrpcMarker,);
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        (grpc,): Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        *self.seen.transport.lock().unwrap() = Some(grpc.transport().clone());
        let (prefix, also_duplicate, seen) = (self.prefix, self.also_duplicate, self.seen);
        let add = move || -> Result<(), DuplicateService> {
            add_greeter(&grpc, prefix)?;
            if also_duplicate {
                let ran = seen.duplicate_add_ran.clone();
                let again = grpc.add_service(GREETER, None, move |routes| {
                    *ran.lock().unwrap() = true;
                    routes.add_service(GreeterServer::new(RawGreeter("second")))
                });
                *seen.duplicate.lock().unwrap() = Some(again);
            }
            Ok(())
        };
        match self.stage {
            Stage::Build => add()?,
            Stage::AfterRoutes => ctx.after_routes(move |_routes| add().unwrap()),
        }
        Ok(())
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn hello(name: &str) -> HelloRequest {
    HelloRequest { name: name.into() }
}

async fn tick_subjects<T>(mut ticker: TickerClient<T>) -> Vec<String>
where
    T: tonic::client::GrpcService<tonic::body::Body>,
    T::Error: Into<tonic::codegen::StdError>,
    T::ResponseBody: tonic::codegen::Body<Data = tonic::codegen::Bytes> + Send + 'static,
    <T::ResponseBody as tonic::codegen::Body>::Error: Into<tonic::codegen::StdError> + Send,
{
    ticker
        .watch(WatchRequest { count: 2 })
        .await
        .unwrap()
        .into_inner()
        .map(|tick| tick.unwrap().subject)
        .collect()
        .await
}

/// Boot the app on real sockets with the two plugins in the given order and
/// check that both the plugin's raw service and the app's own answer.
async fn serve_and_call(multiplexed: bool, stage: Stage, grpc_first: bool) {
    let case = format!("multiplexed={multiplexed} stage={stage:?} grpc_first={grpc_first}");
    let http_port = free_port();
    let grpc_port = if multiplexed { http_port } else { free_port() };
    let server_plugin = || {
        if multiplexed {
            GrpcServer::multiplexed()
        } else {
            GrpcServer::on_port(format!("127.0.0.1:{grpc_port}"))
        }
    };
    let raw = RawServices::new(stage);
    let seen = raw.seen.clone();

    // Two builder types (the install order is part of the type), one tail.
    macro_rules! boot {
        ($builder:expr) => {{
            let app = $builder
                .build_state()
                .await
                .register_grpc_service::<AppTicker>()
                .register_controller::<PingController>();
            let prepared = app.prepare(&format!("127.0.0.1:{http_port}"));
            let stop = prepared.stop_handle();
            let server =
                r2e::rt::spawn(async move { prepared.run().await.map_err(|e| e.to_string()) });
            (stop, server)
        }};
    }
    let (stop, server) = if grpc_first {
        boot!(AppBuilder::new().plugin(server_plugin()).plugin(raw))
    } else {
        boot!(AppBuilder::new().plugin(raw).plugin(server_plugin()))
    };

    let channel = connect_channel(grpc_port).await;
    let reply = GreeterClient::new(channel.clone())
        .say_hello(hello("e2e"))
        .await
        .unwrap_or_else(|e| panic!("{case}: raw service did not answer: {e}"));
    assert_eq!(reply.get_ref().message, "raw e2e", "{case}");
    assert_eq!(
        tick_subjects(TickerClient::new(channel)).await,
        ["app", "app"],
        "{case}: the app's own service still answers"
    );

    let expected = if multiplexed {
        GrpcTransport::Multiplexed
    } else {
        GrpcTransport::SeparatePort(format!("127.0.0.1:{grpc_port}"))
    };
    assert_eq!(seen.transport.lock().unwrap().clone(), Some(expected), "{case}");

    stop_and_await_clean(stop, server).await;
}

// ── Both transports × both stages × both install orders ─────────────────

#[r2e::test]
async fn a_plugin_service_is_served_on_the_multiplexed_port() {
    for stage in [Stage::Build, Stage::AfterRoutes] {
        for grpc_first in [true, false] {
            serve_and_call(true, stage, grpc_first).await;
        }
    }
}

#[r2e::test]
async fn a_plugin_service_is_served_on_the_separate_port() {
    for stage in [Stage::Build, Stage::AfterRoutes] {
        for grpc_first in [true, false] {
            serve_and_call(false, stage, grpc_first).await;
        }
    }
}

// ── Path prefix ─────────────────────────────────────────────────────────

#[r2e::test]
async fn a_prefixed_plugin_service_answers_under_its_prefix_only() {
    let port = free_port();
    let mut raw = RawServices::new(Stage::Build);
    raw.prefix = Some("/acme");

    let app = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(raw)
        .build_state()
        .await
        .register_grpc_service::<AppTicker>()
        .register_controller::<PingController>();
    let prepared = app.prepare(&format!("127.0.0.1:{port}"));
    let stop = prepared.stop_handle();
    let server = r2e::rt::spawn(async move { prepared.run().await.map_err(|e| e.to_string()) });

    let channel = connect_channel(port).await;

    // `/acme/greeter.Greeter/SayHello`: the client's origin carries the prefix.
    let origin: http::Uri = format!("http://127.0.0.1:{port}/acme").parse().unwrap();
    let reply = GreeterClient::with_origin(channel.clone(), origin)
        .say_hello(hello("nested"))
        .await
        .unwrap();
    assert_eq!(reply.get_ref().message, "raw nested");

    // Not at the root…
    let err = GreeterClient::new(channel.clone())
        .say_hello(hello("root"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unimplemented);

    // …where the app's `#[grpc_routes]` service is untouched.
    assert_eq!(tick_subjects(TickerClient::new(channel)).await, ["app", "app"]);

    stop_and_await_clean(stop, server).await;
}

// ── Duplicate name ──────────────────────────────────────────────────────

#[r2e::test]
async fn a_second_registration_of_a_name_is_an_error_and_changes_nothing() {
    for stage in [Stage::Build, Stage::AfterRoutes] {
        let mut raw = RawServices::new(stage);
        raw.also_duplicate = true;
        let seen = raw.seen.clone();

        let app = AppBuilder::new()
            .plugin(GrpcServer::multiplexed())
            .plugin(raw)
            .build_state()
            .await
            .register_controller::<PingController>();
        let app = TestApp::from_builder(app);

        let outcome = seen.duplicate.lock().unwrap().take().unwrap();
        let err = outcome.unwrap_err();
        assert_eq!(err, DuplicateService { name: "greeter.Greeter" });
        assert_eq!(err.to_string(), "gRPC service 'greeter.Greeter' is already registered");
        assert!(!*seen.duplicate_add_ran.lock().unwrap(), "the closure never ran");

        // The first registration is the one served, once.
        let grpc = app.grpc();
        assert_eq!(grpc.service_names(), ["greeter.Greeter"]);
        let reply = GreeterClient::new(grpc).say_hello(hello("x")).await.unwrap();
        assert_eq!(reply.get_ref().message, "raw x");
    }
}

/// The name is shared with the app-level registration: a `#[grpc_routes]`
/// service of the same name as a plugin's is refused the usual way.
#[controller]
pub struct AppGreeter {}

#[grpc_routes(proto::greeter::greeter_server::Greeter)]
impl AppGreeter {
    async fn say_hello(
        &self,
        _request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Err(tonic::Status::unimplemented("never registered"))
    }

    async fn say_hello_admin(
        &self,
        _request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Err(tonic::Status::unimplemented("never registered"))
    }
}

#[r2e::test]
#[should_panic(expected = "gRPC service 'greeter.Greeter'")]
async fn an_app_service_cannot_reuse_a_plugin_service_name() {
    let _ = AppBuilder::new()
        .plugin(GrpcServer::multiplexed())
        .plugin(RawServices::new(Stage::Build))
        .build_state()
        .await
        .register_grpc_service::<AppGreeter>();
}

// ── `app.grpc()` ────────────────────────────────────────────────────────

pub struct PluginServicesApp;

impl App for PluginServicesApp {
    type Env = ();

    async fn setup() -> Result<(), BootError> {
        Ok(())
    }

    async fn build(b: AppBuilder, _env: ()) -> Result<impl BootableApp, BootError> {
        Ok(b
            // Never bound under `TestApp`.
            .plugin(GrpcServer::on_port("127.0.0.1:0"))
            .plugin(RawServices::new(Stage::AfterRoutes))
            .build_state()
            .await
            .register_grpc_service::<AppTicker>()
            .register_controller::<PingController>())
    }
}

#[r2e::test]
async fn the_test_channel_sees_a_plugin_service() {
    let app = TestApp::boot::<PluginServicesApp>().await;
    let grpc = app.grpc();
    assert_eq!(grpc.service_names(), ["ticker.Ticker", "greeter.Greeter"]);

    let reply = GreeterClient::new(grpc.clone())
        .say_hello(hello("in-process"))
        .await
        .unwrap();
    assert_eq!(reply.get_ref().message, "raw in-process");
    assert_eq!(tick_subjects(TickerClient::new(grpc)).await, ["app", "app"]);

    // The marker is an ordinary bean: the transport is readable from it.
    assert_eq!(
        *app.bean::<GrpcMarker>().transport(),
        GrpcTransport::SeparatePort("127.0.0.1:0".into())
    );
}

pub struct PrefixedApp;

impl App for PrefixedApp {
    type Env = ();

    async fn setup() -> Result<(), BootError> {
        Ok(())
    }

    async fn build(b: AppBuilder, _env: ()) -> Result<impl BootableApp, BootError> {
        let mut raw = RawServices::new(Stage::Build);
        raw.prefix = Some("/acme");
        Ok(b
            .plugin(raw)
            .plugin(GrpcServer::multiplexed())
            .build_state()
            .await
            .register_controller::<PingController>())
    }
}

#[r2e::test]
async fn the_test_channel_reaches_a_prefixed_plugin_service() {
    let app = TestApp::boot::<PrefixedApp>().await;
    assert_eq!(*app.bean::<GrpcMarker>().transport(), GrpcTransport::Multiplexed);

    let origin = http::Uri::from_static("http://in-process/acme");
    let reply = GreeterClient::with_origin(app.grpc(), origin)
        .say_hello(hello("nested"))
        .await
        .unwrap();
    assert_eq!(reply.get_ref().message, "raw nested");
}
