//! One domain error, three ports, at runtime (#1658): the same
//! `#[derive(ApiError)]` value leaves one app through an HTTP route, a
//! `#[grpc_routes]` method and an MCP `#[tool]`. `llm/error-handling.md`
//! only compiles that shape; the pairwise tests are
//! `r2e-mcp/tests/server/api_error.rs` and `r2e-grpc/tests/error_projection.rs`.
//!
//! Hosted here because this crate already depends on the three ports. `proto`
//! is the hand-written stand-in of the gRPC test (no `protoc`): its
//! `GreeterServer::new` keeps the wrapper `#[grpc_routes]` generated, so the
//! test calls the tonic method and reads the `Status` it puts on the wire.

use r2e::prelude::*;
use r2e::r2e_grpc::tonic::{self, Code};
use r2e::r2e_grpc::{AppBuilderGrpcExt, GrpcServer};
use r2e::r2e_mcp::testing::{McpTestError, McpTestExt};
use r2e::r2e_mcp::{AppBuilderMcpExt, McpServer};
use r2e_test::TestApp;

pub mod proto {
    #[derive(Clone, Default)]
    pub struct HelloRequest {
        pub name: String,
    }

    #[derive(Clone, Debug, Default)]
    pub struct HelloReply;

    pub mod greeter_server {
        use super::{HelloReply, HelloRequest};
        use r2e::r2e_grpc::tonic;
        use std::sync::{Arc, Mutex};

        pub const SERVICE_NAME: &str = "greeter.Greeter";

        #[tonic::async_trait]
        pub trait Greeter: Send + Sync + 'static {
            async fn say_hello(
                &self,
                request: tonic::Request<HelloRequest>,
            ) -> Result<tonic::Response<HelloReply>, tonic::Status>;
        }

        /// The wrapper `#[grpc_routes]` registered.
        pub static REGISTERED: Mutex<Option<Arc<dyn Greeter>>> = Mutex::new(None);

        #[derive(Clone)]
        pub struct GreeterServer;

        impl GreeterServer {
            pub fn new(inner: impl Greeter) -> Self {
                *REGISTERED.lock().unwrap() = Some(Arc::new(inner));
                Self
            }
        }

        impl tonic::server::NamedService for GreeterServer {
            const NAME: &'static str = SERVICE_NAME;
        }

        impl tower::Service<http::Request<tonic::body::Body>> for GreeterServer {
            type Response = http::Response<tonic::body::Body>;
            type Error = std::convert::Infallible;
            type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

            fn poll_ready(
                &mut self,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Result<(), Self::Error>> {
                std::task::Poll::Ready(Ok(()))
            }

            fn call(&mut self, _req: http::Request<tonic::body::Body>) -> Self::Future {
                std::future::ready(Ok(http::Response::new(tonic::body::Body::empty())))
            }
        }
    }
}

#[derive(Debug, ApiError)]
pub enum ShopError {
    #[error(status = UNAUTHORIZED, message = "sign in first")]
    SignIn,
    #[error(status = NOT_FOUND, message = "item {0} not found")]
    NotFound(String),
    #[error(status = CONFLICT, message = "item {0} already exists")]
    Duplicate(String),
    #[error(status = BAD_REQUEST, message = "bad sku")]
    BadSku,
    #[error(status = INTERNAL_SERVER_ERROR, message = "storage failure")]
    Storage(#[from] std::io::Error),
}

fn find(sku: &str) -> Result<String, ShopError> {
    Err(match sku {
        "anon" => ShopError::SignIn,
        "dup" => ShopError::Duplicate("dup".to_owned()),
        "bad" => ShopError::BadSku,
        "disk" => std::io::Error::other("/var/secret is full").into(),
        other => ShopError::NotFound(other.to_owned()),
    })
}

#[controller(path = "/items")]
pub struct ShopHttp;

#[routes]
impl ShopHttp {
    #[get("/{sku}")]
    async fn get(&self, Path(sku): Path<String>) -> Result<String, ShopError> {
        find(&sku)
    }
}

#[controller]
pub struct ShopGrpc;

#[grpc_routes(proto::greeter_server::Greeter)]
impl ShopGrpc {
    async fn say_hello(
        &self,
        request: tonic::Request<proto::HelloRequest>,
    ) -> Result<tonic::Response<proto::HelloReply>, ShopError> {
        find(&request.get_ref().name)?;
        Ok(tonic::Response::new(proto::HelloReply))
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct Sku {
    sku: String,
}

#[controller]
pub struct ShopMcp;

#[routes]
impl ShopMcp {
    #[tool]
    async fn find(&self, Params(p): Params<Sku>) -> Result<String, ShopError> {
        find(&p.sku)
    }
}

#[r2e::test]
async fn one_domain_error_projects_on_http_grpc_and_mcp() {
    let builder = AppBuilder::new()
        .plugin(McpServer::new())
        .plugin(GrpcServer::on_port("127.0.0.1:0"))
        .build_state()
        .await
        .register_controller::<ShopHttp>()
        .register_grpc_service::<ShopGrpc>()
        .register_mcp_service::<ShopMcp>();
    let greeter = proto::greeter_server::REGISTERED.lock().unwrap().clone().unwrap();
    let app = TestApp::from_builder(builder);
    let mcp = app.mcp().await;

    // sku → HTTP status, message (the same on the three ports), gRPC code
    // (`rejection_to_status`), tool JSON-RPC code (`None` = an `isError`
    // result; docs/features/25-mcp.md § Domain errors shared with HTTP).
    for (sku, status, message, grpc, rpc) in [
        ("anon", 401, "sign in first", Code::Unauthenticated, Some(-32600)),
        ("carol", 404, "item carol not found", Code::NotFound, Some(-32002)),
        ("dup", 409, "item dup already exists", Code::Aborted, None),
        ("bad", 400, "bad sku", Code::InvalidArgument, Some(-32602)),
        ("disk", 500, "storage failure", Code::Internal, Some(-32603)),
    ] {
        let http = app.get(&format!("/items/{sku}")).send().await;
        let body = String::from_utf8_lossy(&http.body).into_owned();
        assert_eq!(http.status.as_u16(), status, "{sku}: {body}");
        assert_eq!(body, format!(r#"{{"error":"{message}"}}"#), "{sku}");

        let request = tonic::Request::new(proto::HelloRequest { name: sku.to_owned() });
        let grpc_status = greeter.say_hello(request).await.unwrap_err();
        assert_eq!(grpc_status.code(), grpc, "{sku}: {grpc_status:?}");
        assert_eq!(grpc_status.message(), message, "{sku}");

        let args = serde_json::json!({ "sku": sku });
        let tool = mcp.call_tool_text("find", args).await.unwrap_err();
        let wire = match &tool {
            McpTestError::Rpc { code, message, .. } => (Some(*code), message.clone()),
            other => (None, other.tool_error_text().expect("an isError result")),
        };
        assert_eq!(wire, (rpc, message.to_owned()), "{sku}: {tool:?}");

        for seen in [body, format!("{grpc_status:?}"), format!("{tool:?}")] {
            assert!(!seen.contains("/var/secret"), "{sku}: {seen}");
        }
    }
}
