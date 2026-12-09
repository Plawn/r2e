//! The protocol bridges of the MCP handler that the other suites do not
//! cross:
//!
//! * the methods rmcp models itself (`tasks/update`, `tasks/cancel`,
//!   `resources/directory/read`) reach their `#[method]` routes with their
//!   params;
//! * request extensions reach every member call (resource, prompt, method,
//!   completion), and a method resolves an identity from them;
//! * legacy `resources/subscribe` outlives its first update, and
//!   `resources/unsubscribe` ends it;
//! * a sessionless `subscriptions/listen` stream relays each changed family
//!   once, and only that family;
//! * a deleted session is gone from `McpSessions` even while a handle holds
//!   it;
//! * tool annotations, raw tool results and no-params dynamic members keep
//!   their wire shape.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use r2e_core::http::{Body, Request, Routes, StatusCode};
use r2e_core::prelude::*;
use r2e_core::AppBuilder;
use r2e_mcp::{
    AppBuilderMcpExt, Completion, DynamicPrompt, DynamicResource, DynamicTool, McpRegistry,
    McpServer, McpSessions, MethodCall, PromptCall, PromptRoute, ResourceCall, ResourceRoute,
    ToolCall, ToolRoute,
};
use rmcp::model::{CallToolResult, ContentBlock};
// The tests driving the in-process client (`app.mcp()`) need feature
// `testing`; the HTTP-driven ones run under every feature set.
#[cfg(feature = "testing")]
use r2e_mcp::McpResourceUpdates;
#[cfg(feature = "testing")]
use r2e_mcp::testing::{McpNotification, McpTestExt};
#[cfg(feature = "testing")]
use r2e_test::TestApp;
#[cfg(feature = "testing")]
use rmcp::model::{
    ReadResourceDirectoryRequestParams, SubscribeRequestParams, UnsubscribeRequestParams,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::support;

const SKILLS: &str = "io.modelcontextprotocol/skills";
const TASKS: &str = "io.modelcontextprotocol/tasks";

/// A typed request extension only an in-process caller can attach.
#[derive(Clone)]
pub struct Workspace(&'static str);

fn workspace(found: Option<Workspace>) -> String {
    found.map_or_else(|| "<none>".to_owned(), |w| w.0.to_owned())
}

/// The calls the task methods received: method name and params.
#[derive(Clone, Default)]
pub struct Received(Arc<Mutex<Vec<(String, Value)>>>);

impl Received {
    fn record(&self, call: &MethodCall) -> Value {
        self.0
            .lock()
            .unwrap()
            .push((call.method.clone(), call.params.clone()));
        json!({})
    }

    fn take(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[controller]
pub struct Bridged {
    #[inject]
    received: Received,
}

#[routes]
impl Bridged {
    #[method(name = "tasks/update")]
    async fn update(&self, call: MethodCall) -> Value {
        self.received.record(&call)
    }

    #[method(name = "tasks/cancel")]
    async fn cancel(&self, call: MethodCall) -> Value {
        self.received.record(&call)
    }

    #[method(name = "resources/directory/read")]
    async fn directory(&self, call: MethodCall) -> Value {
        let uri = call.params["uri"].as_str().unwrap_or_default();
        json!({ "resources": [{ "uri": format!("{uri}/a.md"), "name": "a" }] })
    }

    #[method(name = "acme/workspace")]
    async fn method_workspace(&self, call: MethodCall) -> Value {
        json!({
            "extension": workspace(call.extension()),
            "identity": workspace(call.identity()),
        })
    }

    /// The caller's workspace.
    #[resource(uri = "ws://current")]
    async fn current(&self, call: ResourceCall) -> String {
        workspace(call.extension())
    }

    /// A named workspace, completed from the caller's.
    #[resource(uri = "ws://{name}/info", complete(name = "workspaces"))]
    async fn named(&self, call: ResourceCall) -> String {
        call.variables["name"].clone()
    }

    #[completion]
    async fn workspaces(&self, c: Completion) -> Vec<String> {
        vec![workspace(c.extension())]
    }

    /// The caller's workspace, as a prompt.
    #[prompt]
    async fn where_am_i(&self, call: PromptCall) -> String {
        workspace(call.extension())
    }

    /// Watched.
    #[resource(uri = "watch://a")]
    async fn watch_a(&self) -> &'static str {
        "a"
    }

    /// Watched too.
    #[resource(uri = "watch://b")]
    async fn watch_b(&self) -> &'static str {
        "b"
    }

    /// Only the open-world hint.
    #[tool(open_world)]
    async fn wander(&self) -> &'static str {
        "far"
    }

    /// A result built by hand, sent as is.
    #[tool]
    async fn raw(&self) -> CallToolResult {
        CallToolResult::success(vec![ContentBlock::text("raw")])
    }
}

fn server() -> McpServer {
    McpServer::new()
        .with_extension(SKILLS, json!({ "directoryRead": true }))
        .with_extension(TASKS, json!({}))
}

#[cfg(feature = "testing")]
async fn test_app() -> TestApp {
    let builder = AppBuilder::new()
        .provide(Received::default())
        .plugin(server())
        .build_state()
        .await
        .register_mcp_service::<Bridged>();
    TestApp::from_builder(builder)
}

struct Http {
    router: Routes,
    registry: McpRegistry,
    sessions: McpSessions,
    received: Received,
}

async fn http_app() -> Http {
    let app = AppBuilder::new()
        .provide(Received::default())
        .plugin(server())
        .build_state()
        .await
        .register_mcp_service::<Bridged>();
    let registry = app.bean_context().try_get::<McpRegistry>().unwrap();
    let sessions = app.bean_context().try_get::<McpSessions>().unwrap();
    let received = app.bean_context().try_get::<Received>().unwrap();
    Http {
        router: app.build(),
        registry,
        sessions,
        received,
    }
}

// ── Methods rmcp models itself ─────────────────────────────────────────────

/// One sessionless 2026-07-28 request from a client declaring the tasks
/// extension (rmcp gates `tasks/*` on it).
async fn send_task(router: &Routes, method: &str, task_id: &str, extra: Value) {
    let mut params = json!({
        "taskId": task_id,
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {
                "extensions": { TASKS: {} },
            },
        },
    });
    if let (Some(params), Value::Object(extra)) = (params.as_object_mut(), extra) {
        params.extend(extra);
    }
    let response = support::post_with_headers(
        router,
        "/mcp",
        None,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", method),
            ("mcp-name", task_id),
        ],
        &json!({ "jsonrpc": "2.0", "id": 3, "method": method, "params": params }),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.raw_body);
    assert!(
        response.message().get("error").is_none(),
        "{}",
        response.raw_body
    );
}

#[r2e_core::test]
async fn task_methods_reach_their_routes_with_their_params() {
    let Http {
        router, received, ..
    } = http_app().await;
    // Well-formed params: rmcp parses them into its typed request and calls
    // the handler's `update_task` / `cancel_task`, not the custom fallback.
    let responses = json!({ "inputResponses": { "confirm": { "action": "accept" } } });
    send_task(&router, "tasks/update", "t-1", responses).await;
    send_task(&router, "tasks/cancel", "t-2", json!({})).await;

    let received = received.take();
    assert_eq!(received.len(), 2, "{received:?}");
    assert_eq!(received[0].0, "tasks/update");
    assert_eq!(received[0].1["taskId"], "t-1", "{received:?}");
    assert_eq!(
        received[0].1["inputResponses"]["confirm"]["action"], "accept",
        "{received:?}"
    );
    assert_eq!(received[1].0, "tasks/cancel");
    assert_eq!(received[1].1["taskId"], "t-2", "{received:?}");
}

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
async fn directory_read_returns_the_routes_result() {
    let app = test_app().await;
    let mcp = app.mcp().await;
    let listed = mcp
        .session()
        .read_resource_directory(ReadResourceDirectoryRequestParams::new("skill://acme"))
        .await
        .unwrap();
    let uris: Vec<_> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(uris, ["skill://acme/a.md"]);
}

// ── Request extensions on every member call ────────────────────────────────

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
async fn every_member_call_sees_the_request_extensions() {
    let app = test_app().await;
    let mcp = app.mcp().extension(Workspace("acme")).await;

    assert_eq!(
        mcp.read_resource_text("ws://current").await.unwrap(),
        "acme"
    );

    let prompt =
        serde_json::to_value(mcp.get_prompt("where_am_i", json!({})).await.unwrap()).unwrap();
    assert_eq!(prompt["messages"][0]["content"]["text"], "acme", "{prompt}");

    let method = mcp
        .call_method_raw("acme/workspace", json!({}))
        .await
        .unwrap();
    assert_eq!(
        method,
        json!({ "extension": "acme", "identity": "acme" }),
        "{method}"
    );

    let completed = mcp
        .session()
        .complete_resource_simple("ws://{name}/info", "name", "")
        .await
        .unwrap();
    assert_eq!(completed, ["acme"]);

    // Without the extension, every member says so.
    let bare = app.mcp().await;
    assert_eq!(
        bare.read_resource_text("ws://current").await.unwrap(),
        "<none>"
    );
    let method = bare
        .call_method_raw("acme/workspace", json!({}))
        .await
        .unwrap();
    assert_eq!(method["identity"], "<none>", "{method}");
}

// ── Legacy resource subscriptions ──────────────────────────────────────────

#[cfg(feature = "testing")]
fn updated(uri: &'static str) -> impl Fn(&McpNotification) -> bool {
    move |n| matches!(n, McpNotification::ResourceUpdated { uri: seen } if seen == uri)
}

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
#[allow(deprecated)] // `resources/subscribe`: still the 2025-06-18 way.
async fn a_subscription_outlives_its_first_update() {
    let app = test_app().await;
    let mcp = app.mcp().await;
    mcp.session()
        .subscribe(SubscribeRequestParams::new("watch://a"))
        .await
        .unwrap();
    let updates = app.bean::<McpResourceUpdates>();

    updates.notify("watch://a");
    mcp.wait_for(updated("watch://a")).await;
    mcp.clear_notifications();

    updates.notify("watch://a");
    mcp.wait_for(updated("watch://a")).await;
}

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
#[allow(deprecated)] // `resources/(un)subscribe`: still the 2025-06-18 way.
async fn an_unsubscribed_uri_gets_no_more_updates() {
    let app = test_app().await;
    let mcp = app.mcp().await;
    for uri in ["watch://a", "watch://b"] {
        mcp.session()
            .subscribe(SubscribeRequestParams::new(uri))
            .await
            .unwrap();
    }
    mcp.session()
        .unsubscribe(UnsubscribeRequestParams::new("watch://a"))
        .await
        .unwrap();

    // One forwarder relays both URIs in order: once `b` is here, `a` would
    // have been too.
    let updates = app.bean::<McpResourceUpdates>();
    updates.notify("watch://a");
    updates.notify("watch://b");
    mcp.wait_for(updated("watch://b")).await;
    let notifications = mcp.notifications();
    assert!(
        !notifications.iter().any(updated("watch://a")),
        "{notifications:?}"
    );
}

// ── `subscriptions/listen` list changes ────────────────────────────────────

/// A sessionless `subscriptions/listen` stream, read one JSON-RPC message
/// at a time.
struct Listen {
    body: Body,
    buffer: String,
}

impl Listen {
    async fn open(router: &Routes) -> Listen {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "subscriptions/listen",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "notifications": {
                    "toolsListChanged": true,
                    "resourcesListChanged": true,
                    "promptsListChanged": true,
                },
            },
        });
        let request = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "subscriptions/listen")
            .body(Body::from(request.to_string()))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut listen = Listen {
            body: response.into_body(),
            buffer: String::new(),
        };
        listen
            .until(
                "notifications/subscriptions/acknowledged",
                Duration::from_secs(2),
            )
            .await
            .expect("no acknowledgement");
        listen
    }

    /// The `method` of the next message, `None` once `wait` elapses.
    async fn next(&mut self, wait: Duration) -> Option<String> {
        r2e_core::rt::timeout(wait, async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let event: String = self.buffer.drain(..end + 2).collect();
                    let data = event
                        .lines()
                        .filter_map(|line| line.strip_prefix("data:"))
                        .collect::<String>();
                    let Ok(message) = serde_json::from_str::<Value>(data.trim()) else {
                        continue;
                    };
                    if let Some(method) = message["method"].as_str() {
                        return method.to_owned();
                    }
                    continue;
                }
                let frame = self
                    .body
                    .frame()
                    .await
                    .expect("the listen stream ended")
                    .unwrap();
                if let Some(data) = frame.data_ref() {
                    self.buffer.push_str(&String::from_utf8_lossy(data));
                }
            }
        })
        .await
        .ok()
    }

    /// Every method up to and including `method`.
    async fn until(&mut self, method: &str, wait: Duration) -> Option<Vec<String>> {
        let mut seen = Vec::new();
        loop {
            let next = self.next(wait).await?;
            let done = next == method;
            seen.push(next);
            if done {
                return Some(seen);
            }
        }
    }
}

const TOOLS_CHANGED: &str = "notifications/tools/list_changed";
const RESOURCES_CHANGED: &str = "notifications/resources/list_changed";
const PROMPTS_CHANGED: &str = "notifications/prompts/list_changed";

fn tool_route(name: String) -> ToolRoute {
    DynamicTool::new(name).handler(|_call: ToolCall| async { "t" })
}

fn resource_route(uri: &str) -> ResourceRoute {
    DynamicResource::new(uri.to_owned(), "r").handler(|_call: ResourceCall| async { "r" })
}

fn prompt_route(name: &'static str) -> PromptRoute {
    DynamicPrompt::new(name).handler(|_call: PromptCall| async { "p" })
}

#[r2e_core::test]
async fn a_listen_stream_relays_each_changed_family_once() {
    let Http {
        router, registry, ..
    } = http_app().await;
    let mut listen = Listen::open(&router).await;

    // rmcp acknowledges before the relay subscribes: add tools until one
    // change makes it through, then drain up to a prompt change.
    let mut primed = false;
    for i in 0..200 {
        registry.add_tool(tool_route(format!("prime-{i}"))).unwrap();
        if listen.next(Duration::from_millis(20)).await.is_some() {
            primed = true;
            break;
        }
    }
    assert!(primed, "the listen stream never relayed a change");
    registry.add_prompt(prompt_route("marker")).unwrap();
    listen
        .until(PROMPTS_CHANGED, Duration::from_secs(2))
        .await
        .expect("no prompt change after priming");

    // One change per family: one notification each, nothing else.
    registry.add_tool(tool_route("late".to_owned())).unwrap();
    registry.add_resource(resource_route("late://r")).unwrap();
    registry.add_prompt(prompt_route("late")).unwrap();
    let seen = listen
        .until(PROMPTS_CHANGED, Duration::from_secs(2))
        .await
        .expect("missing list changes");
    assert_eq!(seen, [TOOLS_CHANGED, RESOURCES_CHANGED, PROMPTS_CHANGED]);
}

// ── Session teardown ───────────────────────────────────────────────────────

#[r2e_core::test]
async fn a_deleted_session_is_gone_even_while_a_handle_holds_it() {
    let Http {
        router, sessions, ..
    } = http_app().await;
    let session = support::initialize(&router, "/mcp").await;
    let _held = sessions.get(&session).expect("live session");

    let request = Request::builder()
        .method("DELETE")
        .uri("/mcp")
        .header("host", "localhost")
        .header("mcp-session-id", session.as_str())
        .header("mcp-protocol-version", support::PROTOCOL_VERSION)
        .body(Body::empty())
        .unwrap();
    let status = router.clone().oneshot(request).await.unwrap().status();
    assert!(status.is_success(), "{status}");

    let gone = r2e_core::rt::timeout(Duration::from_secs(2), async {
        while sessions.get(&session).is_some() {
            r2e_core::rt::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the held session stayed live after DELETE");
}

// ── Wire shapes ────────────────────────────────────────────────────────────

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
async fn a_lone_open_world_hint_is_advertised() {
    let app = test_app().await;
    let mcp = app.mcp().await;
    let tools = mcp.list_tools().await.unwrap();
    let wander = tools.iter().find(|t| t.name == "wander").expect("wander");
    let annotations = wander.annotations.as_ref().expect("annotations");
    assert_eq!(annotations.open_world_hint, Some(true));
}

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
async fn a_hand_built_tool_result_is_sent_as_is() {
    let app = test_app().await;
    let mcp = app.mcp().await;
    assert_eq!(mcp.call_tool_text("raw", ()).await.unwrap(), "raw");
}

#[cfg(feature = "testing")] // `app.mcp()`
#[r2e_core::test]
async fn no_params_dynamic_members_keep_their_wire_shape() {
    let app = test_app().await;
    let registry = app.bean::<McpRegistry>();
    registry.add_tool(tool_route("bare".to_owned())).unwrap();
    registry.add_prompt(prompt_route("bare")).unwrap();
    let mcp = app.mcp().await;

    let tools = mcp.list_tools().await.unwrap();
    let bare = tools.iter().find(|t| t.name == "bare").expect("bare tool");
    assert_eq!(
        bare.input_schema.get("type"),
        Some(&json!("object")),
        "{:?}",
        bare.input_schema
    );

    let prompts = mcp.list_prompts().await.unwrap();
    let bare = prompts
        .iter()
        .find(|p| p.name == "bare")
        .expect("bare prompt");
    assert!(
        bare.arguments.as_ref().is_none_or(Vec::is_empty),
        "{:?}",
        bare.arguments
    );
}
