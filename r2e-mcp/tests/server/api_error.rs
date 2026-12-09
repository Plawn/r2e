//! One domain error, HTTP and MCP (#1645): a `#[derive(ApiError)]` type is
//! returned as is by an HTTP route and by MCP members, with no `From` into
//! `McpError`. The read-back itself (`Rejection::from_rendered`) is tested in
//! r2e-core, the kind table (`From<Rejection>`) in `rejection.rs`; the gRPC
//! leg is `r2e-grpc/tests/error_projection.rs`.

use r2e_core::http::{Body, Request, Routes, StatusCode};
use r2e_core::prelude::*;
use r2e_core::AppBuilder;
use r2e_mcp::{AppBuilderMcpExt, McpServer, Params, ResourceCall};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::support::{self, initialize};

#[derive(Debug, ApiError)]
pub enum AppError {
    #[error(status = UNAUTHORIZED, message = "sign in first")]
    SignIn,
    #[error(status = NOT_FOUND, message = "item {0} not found")]
    NotFound(String),
    #[error(status = CONFLICT, message = "item {0} already exists")]
    Duplicate(String),
    #[error(status = BAD_REQUEST, message = "bad sku")]
    BadSku,
    /// The source carries a detail HTTP never shows.
    #[error(status = INTERNAL_SERVER_ERROR, message = "storage failure")]
    Storage(#[from] std::io::Error),
}

#[derive(Clone)]
pub struct Shop;

impl Shop {
    pub fn find(&self, sku: &str) -> Result<String, AppError> {
        match sku {
            "apple" => Ok("an apple".to_owned()),
            "anon" => Err(AppError::SignIn),
            "dup" => Err(AppError::Duplicate("dup".to_owned())),
            "bad" => Err(AppError::BadSku),
            "disk" => Err(std::io::Error::other("/var/secret is full").into()),
            other => Err(AppError::NotFound(other.to_owned())),
        }
    }
}

#[controller(path = "/items")]
pub struct ShopHttp {
    #[inject]
    shop: Shop,
}

#[routes]
impl ShopHttp {
    #[get("/{sku}")]
    async fn get(&self, Path(sku): Path<String>) -> Result<Json<String>, AppError> {
        Ok(Json(self.shop.find(&sku)?))
    }
}

#[derive(Deserialize, JsonSchema, ObjectParams)]
pub struct Sku {
    sku: String,
}

#[controller]
pub struct ShopMcp {
    #[inject]
    shop: Shop,
}

#[routes]
impl ShopMcp {
    #[tool]
    async fn find(&self, Params(p): Params<Sku>) -> Result<String, AppError> {
        self.shop.find(&p.sku)
    }

    /// Already `Into<McpError>`: keeps `From<HttpError>`, not the read-back.
    #[tool]
    async fn find_http(&self) -> Result<String, HttpError> {
        Err(HttpError::not_found("gone"))
    }

    #[resource(uri = "shop://{sku}")]
    async fn item(&self, call: ResourceCall) -> Result<String, AppError> {
        self.shop.find(&call.variables["sku"])
    }
}

async fn boot() -> (Routes, String) {
    let router = AppBuilder::new()
        .plugin(McpServer::new())
        .provide(Shop)
        .build_state()
        .await
        .register_mcp_service::<ShopMcp>()
        .register_controller::<ShopHttp>()
        .build();
    let sid = initialize(&router, "/mcp").await;
    (router, sid)
}

async fn http_get(router: &Routes, sku: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .uri(format!("/items/{sku}"))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = r2e_core::http::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn rpc(router: &Routes, sid: &str, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
    let response = support::post(router, "/mcp", Some(sid), &body).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.raw_body);
    response.message().clone()
}

/// `(isError text)` for a tool result, `(code, message)` for a JSON-RPC error.
fn wire(message: &Value) -> (Option<i64>, String) {
    match message.get("error") {
        Some(e) => (
            e["code"].as_i64(),
            e["message"].as_str().unwrap().to_owned(),
        ),
        None => {
            assert_eq!(message["result"]["isError"], true, "{message}");
            (
                None,
                message["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    }
}

#[r2e_core::test]
async fn one_domain_error_projects_on_http_and_mcp() {
    let (router, sid) = boot().await;
    // sku → HTTP status, message (the same on both ports), tool JSON-RPC
    // code (`None` = an `isError` result).
    for (sku, status, message, code) in [
        (
            "anon",
            StatusCode::UNAUTHORIZED,
            "sign in first",
            Some(-32600),
        ),
        (
            "carol",
            StatusCode::NOT_FOUND,
            "item carol not found",
            Some(-32002),
        ),
        ("dup", StatusCode::CONFLICT, "item dup already exists", None),
        ("bad", StatusCode::BAD_REQUEST, "bad sku", Some(-32602)),
        (
            "disk",
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage failure",
            Some(-32603),
        ),
    ] {
        let (http_status, body) = http_get(&router, sku).await;
        assert_eq!(http_status, status, "{sku}: {body}");
        assert_eq!(body, format!(r#"{{"error":"{message}"}}"#), "{sku}");

        let args = json!({ "name": "find", "arguments": { "sku": sku } });
        let got = rpc(&router, &sid, "tools/call", args).await;
        assert!(!got.to_string().contains("/var/secret"), "{sku}: {got}");
        assert_eq!(wire(&got), (code, message.to_owned()), "{sku}: {got}");
    }

    // A resource has no `isError` plane: the 409 is a JSON-RPC error.
    let read = rpc(
        &router,
        &sid,
        "resources/read",
        json!({ "uri": "shop://dup" }),
    )
    .await;
    assert_eq!(
        wire(&read),
        (Some(-32603), "item dup already exists".to_owned())
    );

    let ok = rpc(
        &router,
        &sid,
        "tools/call",
        json!({ "name": "find", "arguments": { "sku": "apple" } }),
    )
    .await;
    assert_eq!(ok["result"]["content"][0]["text"], "an apple", "{ok}");
}

#[r2e_core::test]
async fn an_error_that_converted_before_keeps_its_mapping() {
    let (router, sid) = boot().await;
    let got = rpc(
        &router,
        &sid,
        "tools/call",
        json!({ "name": "find_http", "arguments": {} }),
    )
    .await;
    assert_eq!(wire(&got), (Some(-32002), "gone".to_owned()), "{got}");
}
