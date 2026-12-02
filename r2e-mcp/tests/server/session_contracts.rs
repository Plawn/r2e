//! Small session contracts the end-to-end suites never pinned:
//!
//! * `InMemoryMcpSessionStore` bookkeeping (`contains` / `len` / `is_empty`
//!   / `load`) counts only unexpired records — an expiry instant is already
//!   expired;
//! * `SessionId == &str`;
//! * `ResourceCall` / `PromptCall` / `Completion::session_id` carry the
//!   serving session's id;
//! * `SessionInit::is_persistent` / `parts` as a `session_init` hook sees
//!   them over Streamable HTTP, with and without sessions;
//! * the `McpSession` handle: `remove_prompt`, duplicate session-private
//!   prompts and resource templates, `McpSessions::is_empty`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use r2e_core::http::Routes;
use r2e_core::prelude::*;
use r2e_core::{rt, AppBuilder};
use r2e_mcp::{
    AppBuilderMcpExt, Completion, DynamicPrompt, DynamicResource, InMemoryMcpSessionStore,
    McpError, McpMemberError, McpRegistry, McpServer, McpSessionInit, McpSessionStore,
    McpSessions, PromptCall, PromptRoute, ResourceCall, ResourceRoute, SessionId, SessionInit,
    SessionToolset,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::support;

// ── InMemoryMcpSessionStore ────────────────────────────────────────────────

#[r2e_core::test(flavor = "current_thread", start_paused = true)]
async fn in_memory_store_counts_only_unexpired_records() {
    let store = InMemoryMcpSessionStore::new();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);

    store.store("a", b"one", Duration::from_secs(10)).await.unwrap();
    store.store("b", b"two", Duration::from_secs(10)).await.unwrap();
    // Expires at the very instant it is written (the clock is paused).
    store.store("gone", b"x", Duration::ZERO).await.unwrap();

    assert_eq!(store.len(), 2);
    assert!(!store.is_empty());
    assert!(store.contains("a"));
    assert!(!store.contains("gone"));
    assert!(!store.contains("missing"));
    assert_eq!(store.load("a").await.unwrap(), Some(b"one".to_vec()));
    assert_eq!(store.load("gone").await.unwrap(), None);
    assert_eq!(store.load("missing").await.unwrap(), None);

    // Exactly at the expiry instant of `a` and `b`: both are gone.
    rt::sleep(Duration::from_secs(10)).await;
    assert!(!store.contains("a"));
    assert_eq!(store.len(), 0);
    assert!(store.is_empty());
    assert_eq!(store.load("a").await.unwrap(), None);
}

// ── SessionId ──────────────────────────────────────────────────────────────

#[test]
fn session_id_compares_with_a_str_slice() {
    let id = SessionId::from("agent-1");
    let same: &str = "agent-1";
    let other: &str = "agent-2";
    assert!(id == same);
    assert!(id != other);
}

// ── Member calls carry the session id ──────────────────────────────────────

#[controller]
struct Plain;

#[routes]
impl Plain {
    #[tool]
    async fn ping(&self) -> &'static str {
        "pong"
    }
}

#[derive(Deserialize, JsonSchema, ObjectParams)]
struct LangIn {
    #[allow(dead_code)]
    lang: String,
}

fn shown(id: Option<&SessionId>) -> String {
    id.map(|id| id.to_string())
        .unwrap_or_else(|| "<none>".to_string())
}

struct App {
    router: Routes,
    registry: McpRegistry,
    sessions: McpSessions,
}

async fn app_with(plugin: McpServer) -> App {
    let app = AppBuilder::new()
        .plugin(plugin)
        .build_state()
        .await
        .register_mcp_service::<Plain>();
    let registry = app.bean_context().try_get::<McpRegistry>().unwrap();
    let sessions = app.bean_context().try_get::<McpSessions>().unwrap();
    App {
        router: app.build(),
        registry,
        sessions,
    }
}

#[r2e_core::test]
async fn resource_prompt_and_completion_calls_carry_the_session_id() {
    let App {
        router, registry, ..
    } = app_with(McpServer::new()).await;
    registry
        .add_resource(
            DynamicResource::new("sid://here", "sid")
                .handler(|call: ResourceCall| async move { shown(call.session_id()) }),
        )
        .unwrap();
    registry
        .add_prompt(
            DynamicPrompt::new("sid")
                .with_completion("lang", |c: Completion| async move {
                    vec![shown(c.session_id())]
                })
                .handler(|_p: LangIn, call: PromptCall| async move { shown(call.session_id()) }),
        )
        .unwrap();
    let session = support::initialize(&router, "/mcp").await;

    let read = support::resources_read(&router, "/mcp", &session, "sid://here").await;
    assert_eq!(read["result"]["contents"][0]["text"], session.as_str(), "{read}");

    let prompt =
        support::prompts_get(&router, "/mcp", &session, "sid", json!({ "lang": "rust" })).await;
    assert_eq!(
        prompt["result"]["messages"][0]["content"]["text"],
        session.as_str(),
        "{prompt}"
    );

    let completed = support::post(
        &router,
        "/mcp",
        Some(&session),
        &json!({
            "jsonrpc": "2.0", "id": 9, "method": "completion/complete",
            "params": {
                "ref": { "type": "ref/prompt", "name": "sid" },
                "argument": { "name": "lang", "value": "r" }
            }
        }),
    )
    .await;
    assert_eq!(
        completed.result()["completion"]["values"][0],
        session.as_str(),
        "{}",
        completed.raw_body
    );
}

// ── SessionInit over Streamable HTTP ───────────────────────────────────────

/// `(is_persistent, request path)` of one `session_init` run.
type InitRun = (bool, Option<String>);

/// Records every `session_init` run.
#[derive(Clone, Default)]
struct InitSeen(Arc<Mutex<Vec<InitRun>>>);

impl InitSeen {
    fn runs(&self) -> Vec<InitRun> {
        self.0.lock().unwrap().clone()
    }
}

impl McpSessionInit for InitSeen {
    async fn init(&self, session: &SessionInit) -> Result<SessionToolset, McpError> {
        let path = session.parts().map(|parts| parts.uri.path().to_owned());
        self.0.lock().unwrap().push((session.is_persistent(), path));
        Ok(SessionToolset::new())
    }
}

async fn init_app(plugin: McpServer, seen: &InitSeen) -> Routes {
    AppBuilder::new()
        .provide(seen.clone())
        .plugin(plugin.session_init::<InitSeen>())
        .build_state()
        .await
        .register_mcp_service::<Plain>()
        .build()
}

#[r2e_core::test]
async fn session_init_sees_a_persistent_session_and_its_request_head() {
    let seen = InitSeen::default();
    let router = init_app(McpServer::new(), &seen).await;
    let session = support::initialize(&router, "/mcp").await;
    let _ = support::tools_list(&router, "/mcp", &session).await;
    assert_eq!(seen.runs(), vec![(true, Some("/mcp".to_owned()))]);
}

#[r2e_core::test]
async fn stateless_session_init_runs_per_request_and_is_not_persistent() {
    let seen = InitSeen::default();
    let router = init_app(McpServer::new().stateless(true), &seen).await;
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    for _ in 0..2 {
        let response = support::post(&router, "/mcp", None, &list).await;
        assert!(response.status.is_success(), "{}", response.raw_body);
    }
    assert_eq!(
        seen.runs(),
        vec![(false, Some("/mcp".to_owned())); 2],
        "the hook runs on every stateless request"
    );
}

// ── The McpSession handle ──────────────────────────────────────────────────

fn prompt(name: &'static str) -> PromptRoute {
    DynamicPrompt::new(name).handler(|_p: LangIn, _call: PromptCall| async { "hi" })
}

fn template(uri: &'static str) -> ResourceRoute {
    DynamicResource::new(uri, "tpl").handler(|call: ResourceCall| async move { call.uri })
}

#[r2e_core::test]
async fn session_handle_rejects_duplicates_and_removes_prompts_by_name() {
    let App {
        router, sessions, ..
    } = app_with(McpServer::new()).await;
    assert!(sessions.is_empty());
    let session = support::initialize(&router, "/mcp").await;
    assert!(!sessions.is_empty());
    let handle = sessions.get(&session).expect("live session");

    handle.add_prompt(prompt("p")).unwrap();
    let duplicate = handle.add_prompt(prompt("p")).unwrap_err();
    assert!(
        matches!(duplicate, McpMemberError::Duplicate { kind: "prompt", .. }),
        "{duplicate:?}"
    );

    // Same shape, other variable name: still one template family.
    handle.add_resource(template("tpl://{a}")).unwrap();
    let duplicate = handle.add_resource(template("tpl://{b}")).unwrap_err();
    assert!(
        matches!(
            duplicate,
            McpMemberError::Duplicate {
                kind: "resource template",
                ..
            }
        ),
        "{duplicate:?}"
    );

    handle.add_resource(template("fixed://one")).unwrap();
    let duplicate = handle.add_resource(template("fixed://one")).unwrap_err();
    assert!(
        matches!(duplicate, McpMemberError::Duplicate { kind: "resource", .. }),
        "{duplicate:?}"
    );

    let listed = support::prompts_list(&router, "/mcp", &session).await;
    assert_eq!(support::names(&listed, "prompts"), ["p"]);
    assert!(handle.remove_prompt("p").unwrap());
    assert!(!handle.remove_prompt("p").unwrap());
    let listed = support::prompts_list(&router, "/mcp", &session).await;
    assert!(support::names(&listed, "prompts").is_empty(), "{listed}");
}
