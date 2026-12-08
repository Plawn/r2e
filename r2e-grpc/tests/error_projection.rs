//! One domain error, two ports (#1218): a service returns
//! `Result<T, AppError>` (`#[derive(ApiError)]`), an HTTP route and a
//! `#[grpc_routes]` method both return it **as is**, and the gRPC code and
//! message follow the same table as `rejection_to_status` — never more detail
//! than the HTTP body shows.
//!
//! The proto module is a hand-written stand-in with the shape
//! `tonic-prost-build` emits (no `protoc` needed); its `GreeterServer::new`
//! keeps the generated wrapper so the test can call the tonic trait directly.

use std::sync::Arc;

use r2e_core::http::{Body, Request, Routes, StatusCode};
use r2e_core::prelude::*;
use r2e_grpc::{
    http_error_to_status, response_to_status, AppBuilderGrpcExt, GrpcServer, IntoStatus,
};
use tonic::Code;
use tower::ServiceExt;

pub mod proto {
    #[derive(Clone, Debug, Default)]
    pub struct HelloRequest {
        pub name: String,
    }

    #[derive(Clone, Debug, Default)]
    pub struct HelloReply {
        pub message: String,
    }

    pub mod greeter_server {
        use super::{HelloReply, HelloRequest};
        use std::sync::{Arc, Mutex};

        pub const SERVICE_NAME: &str = "greeter.Greeter";

        #[tonic::async_trait]
        pub trait Greeter: Send + Sync + 'static {
            async fn say_hello(
                &self,
                request: tonic::Request<HelloRequest>,
            ) -> Result<tonic::Response<HelloReply>, tonic::Status>;
            async fn say_http(
                &self,
                request: tonic::Request<HelloRequest>,
            ) -> Result<tonic::Response<HelloReply>, tonic::Status>;
            async fn say_status(
                &self,
                request: tonic::Request<HelloRequest>,
            ) -> Result<tonic::Response<HelloReply>, tonic::Status>;
        }

        /// The last wrapper `#[grpc_routes]` registered.
        pub static REGISTERED: Mutex<Option<Arc<dyn Greeter>>> = Mutex::new(None);

        pub struct GreeterServer<T> {
            inner: Arc<T>,
        }

        impl<T: Greeter> GreeterServer<T> {
            pub fn new(inner: T) -> Self {
                let inner = Arc::new(inner);
                *REGISTERED.lock().unwrap() = Some(inner.clone() as Arc<dyn Greeter>);
                Self { inner }
            }
        }

        impl<T> Clone for GreeterServer<T> {
            fn clone(&self) -> Self {
                Self {
                    inner: Arc::clone(&self.inner),
                }
            }
        }

        impl<T> tonic::server::NamedService for GreeterServer<T> {
            const NAME: &'static str = SERVICE_NAME;
        }

        impl<T: Greeter> tower::Service<http::Request<tonic::body::Body>> for GreeterServer<T> {
            type Response = http::Response<tonic::body::Body>;
            type Error = std::convert::Infallible;
            type Future = std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
            >;

            fn poll_ready(
                &mut self,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Result<(), Self::Error>> {
                std::task::Poll::Ready(Ok(()))
            }

            fn call(&mut self, _req: http::Request<tonic::body::Body>) -> Self::Future {
                Box::pin(async { Ok(http::Response::new(tonic::body::Body::empty())) })
            }
        }
    }
}

use proto::greeter_server::{Greeter, REGISTERED};
use proto::{HelloReply, HelloRequest};

// ── The domain: one error type, one service, no transport type ──────────────

#[derive(Debug, ApiError)]
pub enum AppError {
    #[error(status = NOT_FOUND, message = "user {0} not found")]
    NotFound(String),

    #[error(status = CONFLICT, message = "user {0} already exists")]
    Duplicate(String),

    #[error(status = UNPROCESSABLE_ENTITY, message = "name must not be empty")]
    EmptyName,

    #[error(status = 429, message = "slow down")]
    Throttled,

    /// The source carries a detail HTTP never shows.
    #[error(status = INTERNAL_SERVER_ERROR, message = "storage failure")]
    Storage(#[from] std::io::Error),

    #[error(transparent)]
    Http(#[from] HttpError),
}

#[derive(Clone)]
pub struct UserService;

impl UserService {
    pub fn greet(&self, name: &str) -> Result<String, AppError> {
        match name {
            "" => Err(AppError::EmptyName),
            "alice" => Ok("hello alice".to_owned()),
            "bob" => Err(AppError::Duplicate("bob".to_owned())),
            "busy" => Err(AppError::Throttled),
            "disk" => Err(AppError::Storage(std::io::Error::other("/var/secret is full"))),
            "denied" => Err(HttpError::forbidden("not yours").into()),
            other => Err(AppError::NotFound(other.to_owned())),
        }
    }

    pub fn greet_http(&self, name: &str) -> Result<String, HttpError> {
        match name {
            "alice" => Ok("hello alice".to_owned()),
            "bob" => Err(HttpError::from_status(StatusCode::CONFLICT, "taken")),
            "disk" => Err(HttpError::internal("storage failure")
                .context("greeting")),
            other => Err(HttpError::not_found(format!("user {other} not found"))),
        }
    }
}

// ── HTTP adapter ──────────────────────────────────────────────────────────────

#[controller(path = "/users")]
pub struct UserController {
    #[inject]
    users: UserService,
}

#[routes]
impl UserController {
    #[get("/{name}")]
    async fn get(&self, Path(name): Path<String>) -> Result<Json<String>, AppError> {
        Ok(Json(self.users.greet(&name)?))
    }
}

// ── gRPC adapter ──────────────────────────────────────────────────────────────

#[controller]
pub struct UserGrpc {
    #[inject]
    users: UserService,
}

#[grpc_routes(proto::greeter_server::Greeter)]
impl UserGrpc {
    /// The domain error, as is.
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, AppError> {
        let message = self.users.greet(&request.get_ref().name)?;
        Ok(tonic::Response::new(HelloReply { message }))
    }

    /// The framework error, as is.
    async fn say_http(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, HttpError> {
        let message = self.users.greet_http(&request.get_ref().name)?;
        Ok(tonic::Response::new(HelloReply { message }))
    }

    /// The tonic signature, with `?` through the public projections.
    async fn say_status(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        let name = &request.get_ref().name;
        self.users
            .greet_http(name)
            .map_err(IntoStatus::into_status)?;
        let message = self.users.greet(name).map_err(http_error_to_status)?;
        Ok(tonic::Response::new(HelloReply { message }))
    }
}

async fn boot() -> (Routes, Arc<dyn Greeter>) {
    let app = AppBuilder::new()
        .plugin(GrpcServer::on_port("127.0.0.1:0"))
        .provide(UserService)
        .build_state()
        .await
        .register_grpc_service::<UserGrpc>()
        .register_controller::<UserController>();
    let greeter = REGISTERED
        .lock()
        .unwrap()
        .clone()
        .expect("register_grpc_service built the wrapper");
    (app.build(), greeter)
}

async fn http_get(router: &Routes, name: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .uri(format!("/users/{name}"))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = r2e_core::http::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn hello(name: &str) -> tonic::Request<HelloRequest> {
    tonic::Request::new(HelloRequest {
        name: name.to_owned(),
    })
}

#[r2e_core::test]
async fn one_domain_error_projects_on_http_and_grpc() {
    let (router, greeter) = boot().await;

    // name → (HTTP status, HTTP message, gRPC code)
    let cases = [
        ("carol", StatusCode::NOT_FOUND, "user carol not found", Code::NotFound),
        ("bob", StatusCode::CONFLICT, "user bob already exists", Code::Aborted),
        (
            "busy",
            StatusCode::TOO_MANY_REQUESTS,
            "slow down",
            Code::ResourceExhausted,
        ),
        (
            "disk",
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage failure",
            Code::Internal,
        ),
        ("denied", StatusCode::FORBIDDEN, "not yours", Code::PermissionDenied),
    ];
    for (name, http_status, message, code) in cases {
        let (status, body) = http_get(&router, name).await;
        assert_eq!(status, http_status, "{name}: {body}");
        assert_eq!(
            body,
            format!(r#"{{"error":"{message}"}}"#),
            "{name}: HTTP body"
        );

        let err = greeter.say_hello(hello(name)).await.unwrap_err();
        assert_eq!(err.code(), code, "{name}");
        assert_eq!(err.message(), message, "{name}: same message as HTTP");
        assert!(
            !err.message().contains("/var/secret"),
            "the error source never reaches the wire"
        );
    }

    let (status, body) = http_get(&router, "alice").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, r#""hello alice""#));
    let reply = greeter.say_hello(hello("alice")).await.unwrap();
    assert_eq!(reply.get_ref().message, "hello alice");
}

#[r2e_core::test]
async fn http_error_projects_through_the_rejection_table() {
    let (_router, greeter) = boot().await;

    let not_found = greeter.say_http(hello("carol")).await.unwrap_err();
    assert_eq!(not_found.code(), Code::NotFound);
    assert_eq!(not_found.message(), "user carol not found");

    let conflict = greeter.say_http(hello("bob")).await.unwrap_err();
    assert_eq!(conflict.code(), Code::Aborted);
    assert_eq!(conflict.message(), "taken");

    let internal = greeter.say_http(hello("disk")).await.unwrap_err();
    assert_eq!(internal.code(), Code::Internal);
    assert_eq!(internal.message(), "greeting: storage failure");

    // `?` in a tonic-typed method: HttpError via `IntoStatus`, then the
    // domain error via `http_error_to_status`.
    let by_hand = greeter.say_status(hello("bob")).await.unwrap_err();
    assert_eq!(by_hand.code(), Code::Aborted);
    assert_eq!(by_hand.message(), "taken");
    assert!(greeter.say_status(hello("alice")).await.is_ok());
}

#[test]
fn every_projection_shares_the_rejection_table() {
    // 422 is `InvalidBody` → `InvalidArgument`; 413 by kind is
    // `ResourceExhausted` (the status-only fallback would say
    // `InvalidArgument`).
    for (status, code) in [
        (StatusCode::BAD_REQUEST, Code::InvalidArgument),
        (StatusCode::UNAUTHORIZED, Code::Unauthenticated),
        (StatusCode::FORBIDDEN, Code::PermissionDenied),
        (StatusCode::NOT_FOUND, Code::NotFound),
        (StatusCode::CONFLICT, Code::Aborted),
        (StatusCode::PAYLOAD_TOO_LARGE, Code::ResourceExhausted),
        (StatusCode::UNPROCESSABLE_ENTITY, Code::InvalidArgument),
        (StatusCode::TOO_MANY_REQUESTS, Code::ResourceExhausted),
        (StatusCode::INTERNAL_SERVER_ERROR, Code::Internal),
        (StatusCode::SERVICE_UNAVAILABLE, Code::Unavailable),
        (StatusCode::GATEWAY_TIMEOUT, Code::DeadlineExceeded),
    ] {
        let via_http = HttpError::from_status(status, "m").into_status();
        let via_rejection = Rejection::from_status(status, "m").into_status();
        let via_response = response_to_status(r2e_core::error::error_response(status, "m"));
        for s in [&via_http, &via_rejection, &via_response] {
            assert_eq!(s.code(), code, "{status}");
            assert_eq!(s.message(), "m", "{status}");
        }
    }
    assert_eq!(AppError::EmptyName.into_http_response().status(), 422);
    let empty = http_error_to_status(AppError::EmptyName);
    assert_eq!(empty.code(), Code::InvalidArgument);
    assert_eq!(empty.message(), "name must not be empty");

    // Identity on `Status`.
    let status = tonic::Status::already_exists("dup").into_status();
    assert_eq!((status.code(), status.message()), (Code::AlreadyExists, "dup"));
}

#[test]
fn rendered_headers_travel_as_metadata_and_bodies_without_message_fall_back() {
    let mut response = r2e_core::error::error_response(StatusCode::TOO_MANY_REQUESTS, "wait");
    response.headers_mut().insert(
        "retry-after",
        r2e_core::http::HeaderValue::from_static("7"),
    );
    let status = response_to_status(response);
    assert_eq!(status.code(), Code::ResourceExhausted);
    assert_eq!(status.metadata().get("retry-after").unwrap(), "7");
    assert!(status.metadata().get("content-type").is_none());

    let bare = response_to_status(StatusCode::NOT_FOUND.into_response());
    assert_eq!(bare.code(), Code::NotFound);
    assert_eq!(bare.message(), "Not Found");
}
