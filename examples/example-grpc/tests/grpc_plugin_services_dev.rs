//! A plugin-added tonic service across `r2e dev` hot-patch cycles (#1661).
//!
//! Under `dev-reload` every cycle rebuilds the plugins: `GrpcServer` hands
//! out a marker over a **fresh** registry and the dependent plugin's `build`
//! runs again. So the second cycle's `GrpcMarker::add_service` must not see
//! the first cycle's registration as a duplicate, and both transports must
//! serve the service the rebuilt cycle added — on the separate port too,
//! whose listener is carried over between cycles (task #997).
//!
//! Needs `--features dev-reload`; the hot-patch flag is process-global and
//! one-way, hence one test function in its own target.

mod common;

use std::sync::atomic::{AtomicU32, Ordering};

use common::{connect_channel, free_port, stop_and_await_clean};
use example_grpc::proto::greeter::greeter_client::GreeterClient;
use example_grpc::proto::greeter::greeter_server::{Greeter, GreeterServer};
use example_grpc::proto::greeter::{HelloReply, HelloRequest};
use r2e::prelude::*;
use r2e::r2e_grpc::{GrpcMarker, GrpcServer};
use r2e::{Plugin, PluginBuildContext, PluginBuildError};
use tonic::server::NamedService;

/// The cycle whose plugin build created the answering service.
static CYCLE: AtomicU32 = AtomicU32::new(0);

struct RawGreeter(u32);

#[tonic::async_trait]
impl Greeter for RawGreeter {
    async fn say_hello(
        &self,
        _request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Ok(tonic::Response::new(HelloReply {
            message: format!("cycle {}", self.0),
        }))
    }

    async fn say_hello_admin(
        &self,
        _request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        Err(tonic::Status::unimplemented("not in this test"))
    }
}

struct RawServices;

impl Plugin for RawServices {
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
        let cycle = CYCLE.load(Ordering::SeqCst);
        // `?`: a duplicate left over from the previous cycle would abort boot.
        grpc.add_service(
            <GreeterServer<RawGreeter> as NamedService>::NAME,
            None,
            move |routes| routes.add_service(GreeterServer::new(RawGreeter(cycle))),
        )?;
        Ok(())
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

async fn answering_cycle(grpc_port: u16) -> String {
    GreeterClient::new(connect_channel(grpc_port).await)
        .say_hello(HelloRequest { name: "dev".into() })
        .await
        .expect("the plugin's service answers")
        .into_inner()
        .message
}

/// One serving cycle, the way `r2e::launch!` drives it: build, commit, run.
async fn start_cycle(
    cycle: u32,
    http_port: u16,
    grpc_port: u16,
) -> (StopHandle, r2e::rt::JobHandle<Result<(), String>>) {
    CYCLE.store(cycle, Ordering::SeqCst);
    let server_plugin = if grpc_port == http_port {
        GrpcServer::multiplexed()
    } else {
        GrpcServer::on_port(format!("127.0.0.1:{grpc_port}"))
    };
    let app = AppBuilder::new()
        .plugin(RawServices)
        .plugin(server_plugin)
        .build_state()
        .await
        .register_controller::<PingController>();
    r2e::commit_dev_cycle();
    let prepared = app.prepare(&format!("127.0.0.1:{http_port}"));
    let stop = prepared.stop_handle();
    let server = r2e::rt::spawn(async move { prepared.run().await.map_err(|e| e.to_string()) });
    (stop, server)
}

async fn two_cycles(http_port: u16, grpc_port: u16) {
    r2e::invalidate_state_cache();

    let (_stop, first) = start_cycle(1, http_port, grpc_port).await;
    assert_eq!(answering_cycle(grpc_port).await, "cycle 1");

    // Hot patch: the loop drops the running server and rebuilds.
    first.abort();
    let _ = first.await;

    let (stop, second) = start_cycle(2, http_port, grpc_port).await;
    // A new connection reaches the rebuilt cycle's service; the old server
    // may still be handing the socket over, so allow it a moment.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let cycle = answering_cycle(grpc_port).await;
        if cycle == "cycle 2" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "still served by {cycle}");
        r2e::rt::sleep(std::time::Duration::from_millis(20)).await;
    }
    stop_and_await_clean(stop, second).await;
}

#[r2e::test(flavor = "multi_thread")]
async fn a_plugin_service_is_re_added_and_served_on_every_dev_cycle() {
    r2e::devtools::mark_hot_reload_loop();

    // Separate port: drained by the each-cycle serve hook.
    two_cycles(free_port(), free_port()).await;

    // Multiplexed: drained at `build()` of every cycle.
    let port = free_port();
    two_cycles(port, port).await;
}
