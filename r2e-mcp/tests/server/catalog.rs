//! What the frozen catalog answers outside `*/list`: the tool descriptor
//! rmcp looks up for SEP-2243 `Mcp-Param-*` header validation (catalog and
//! registry tools alike), and the member counts of the boot log line.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use r2e_core::http::{Routes, StatusCode};
use r2e_core::prelude::*;
use r2e_core::AppBuilder;
use r2e_mcp::{
    AppBuilderMcpExt, DynamicTool, McpRegistry, McpServer, Params, ResourceCall, ToolCall,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::Registry;

use crate::support::{self, McpResponse};

// ── Mcp-Param-* validation ─────────────────────────────────────────────────

#[derive(Deserialize, JsonSchema, ObjectParams)]
pub struct RegionIn {
    #[schemars(extend("x-mcp-header" = "Region"))]
    pub region: String,
}

#[controller]
pub struct Regional;

#[routes]
impl Regional {
    /// Echoes its region; the region is mirrored in a header.
    #[tool]
    async fn located(&self, Params(params): Params<RegionIn>) -> String {
        params.region
    }
}

async fn regional_app() -> (Routes, McpRegistry) {
    let app = AppBuilder::new()
        .plugin(McpServer::new())
        .build_state()
        .await
        .register_mcp_service::<Regional>();
    let registry = app.bean_context().try_get::<McpRegistry>().unwrap();
    (app.build(), registry)
}

/// One sessionless 2026-07-28 `tools/call` carrying `Mcp-Param-Region`.
async fn call_with_region(router: &Routes, tool: &str, body: &str, header: &str) -> McpResponse {
    support::post_with_headers(
        router,
        "/mcp",
        None,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/call"),
            ("mcp-name", tool),
            ("mcp-param-region", header),
        ],
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": { "region": body },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            },
        }),
    )
    .await
}

async fn assert_header_checked(router: &Routes, tool: &str) {
    let agreed = call_with_region(router, tool, "eu", "eu").await;
    assert_eq!(agreed.status, StatusCode::OK, "{}", agreed.raw_body);
    assert_eq!(
        agreed.result()["content"][0]["text"], "eu",
        "{}",
        agreed.raw_body
    );

    // Only the tool's own schema says `region` is mirrored in a header.
    let mismatch = call_with_region(router, tool, "eu", "us").await;
    assert_eq!(
        mismatch.status,
        StatusCode::BAD_REQUEST,
        "{}",
        mismatch.raw_body
    );
    assert!(
        mismatch.raw_body.contains("Mcp-Param-Region"),
        "{}",
        mismatch.raw_body
    );
}

#[r2e_core::test]
async fn a_catalog_tool_schema_drives_param_header_validation() {
    let (router, _) = regional_app().await;
    assert_header_checked(&router, "located").await;
}

#[r2e_core::test]
async fn a_registry_tool_schema_drives_param_header_validation() {
    let (router, registry) = regional_app().await;
    registry
        .add_tool(
            DynamicTool::new("roaming")
                .description("Echoes its region")
                .handler(|p: RegionIn, _call: ToolCall| async move { p.region }),
        )
        .unwrap();
    assert_header_checked(&router, "roaming").await;
}

// ── Boot log ───────────────────────────────────────────────────────────────

#[controller]
pub struct Counted;

#[routes]
impl Counted {
    /// One.
    #[tool]
    async fn first(&self) -> &'static str {
        "1"
    }

    /// Two.
    #[tool]
    async fn second(&self) -> &'static str {
        "2"
    }

    /// Fixed.
    #[resource(uri = "mem://fixed")]
    async fn fixed(&self) -> &'static str {
        "fixed"
    }

    /// Template one.
    #[resource(uri = "mem://{a}/one")]
    async fn one(&self, call: ResourceCall) -> String {
        call.variables["a"].clone()
    }

    /// Template two.
    #[resource(uri = "mem://{a}/two")]
    async fn two(&self, call: ResourceCall) -> String {
        call.variables["a"].clone()
    }

    /// Prompt one.
    #[prompt]
    async fn hello(&self) -> &'static str {
        "hello"
    }

    /// Prompt two.
    #[prompt]
    async fn bye(&self) -> &'static str {
        "bye"
    }

    #[method(name = "acme/ping")]
    async fn ping(&self) -> Value {
        json!({})
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<HashMap<String, String>>>>);

struct Fields(HashMap<String, String>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
}

impl<S: Subscriber> Layer<S> for Captured {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields(HashMap::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

/// Boot and request are polled on the test thread (`current_thread`), so
/// the thread-local subscriber only sees this test's events.
#[r2e_core::test(flavor = "current_thread")]
async fn the_mount_line_counts_every_catalog_family() {
    let captured = Captured::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(captured.clone()));
    let _ = AppBuilder::new()
        .plugin(McpServer::new())
        .build_state()
        .await
        .register_mcp_service::<Counted>()
        .build();
    let lines = captured.0.lock().unwrap();
    let mount = lines
        .iter()
        .find(|line| {
            line.get("message")
                .is_some_and(|m| m == "Mounting MCP endpoint")
        })
        .unwrap_or_else(|| panic!("no mount line in {lines:?}"));
    assert_eq!(mount["tools"], r#"["first", "second"]"#, "{mount:?}");
    assert_eq!(mount["resources"], "3", "{mount:?}");
    assert_eq!(mount["prompts"], "2", "{mount:?}");
    assert_eq!(mount["methods"], r#"["acme/ping"]"#, "{mount:?}");
}
