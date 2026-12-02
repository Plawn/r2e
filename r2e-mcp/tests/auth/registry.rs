//! Global registry members (`McpRegistry`) under `mcp.auth.filter-members`:
//! a scoped registry member is hidden from a caller lacking its scope when
//! filtering is on — whether it was added before the mount or after — and
//! listed to everyone when it is off. Every registry member here is scoped,
//! so no unscoped namesake keeps the family's filter alive by accident.

use r2e_core::http::Routes;
use r2e_core::AppBuilder;
use r2e_mcp::auth::McpAuthConfig;
use r2e_mcp::{
    AppBuilderMcpExt, DynamicResource, DynamicTool, McpRegistry, McpServer, ResourceCall, ToolCall,
};
use serde_json::{json, Value};

use crate::fixtures::{
    initialize_auth, offline_auth, pinned, rpc_auth, test_jwt, tool_names, SecuredTools,
};

#[derive(Clone, Copy, PartialEq)]
enum Added {
    BeforeMount,
    AfterMount,
}

fn add_scoped_members(registry: &McpRegistry) {
    registry
        .edit(|edit| {
            edit.add_tool(
                DynamicTool::new("reg_write")
                    .scopes(&["mcp:write"])
                    .handler(|_call: ToolCall| async { "written" }),
            )?;
            edit.add_resource(
                DynamicResource::new("reg://{id}/w", "reg-write")
                    .scopes(&["mcp:write"])
                    .handler(|call: ResourceCall| async move { call.variables["id"].clone() }),
            )
        })
        .unwrap();
}

async fn app(filter_members: bool, added: Added) -> Routes {
    let app = AppBuilder::new()
        .plugin(
            McpServer::new()
                .with_auth(McpAuthConfig {
                    filter_members: Some(filter_members),
                    ..offline_auth()
                })
                .with_token_validator(pinned(&test_jwt())),
        )
        .build_state()
        .await
        .register_mcp_service::<SecuredTools>();
    let registry = app.bean_context().try_get::<McpRegistry>().unwrap();
    if added == Added::BeforeMount {
        add_scoped_members(&registry);
    }
    let router = app.build();
    if added == Added::AfterMount {
        add_scoped_members(&registry);
    }
    router
}

fn token(scopes: &[&str]) -> String {
    test_jwt().token_builder("caller").scopes(scopes).build()
}

/// What `scopes` sees of the two registry members: (tool, template).
async fn sees(router: &Routes, scopes: &[&str]) -> (bool, bool) {
    let token = token(scopes);
    let session = initialize_auth(router, "/mcp", &token).await;
    let tools = rpc_auth(router, "/mcp", &session, &token, "tools/list", json!({})).await;
    let tool = tool_names(&tools["result"]).contains(&"reg_write".to_string());
    let templates = rpc_auth(
        router,
        "/mcp",
        &session,
        &token,
        "resources/templates/list",
        json!({}),
    )
    .await;
    let template = templates["result"]["resourceTemplates"]
        .as_array()
        .unwrap_or_else(|| panic!("{templates}"))
        .iter()
        .any(|t: &Value| t["uriTemplate"] == "reg://{id}/w");
    (tool, template)
}

#[r2e_core::test]
async fn filtering_hides_scoped_registry_members_added_after_the_mount() {
    let router = app(true, Added::AfterMount).await;
    assert_eq!(sees(&router, &["mcp:read"]).await, (false, false));
    assert_eq!(sees(&router, &["mcp:read", "mcp:write"]).await, (true, true));
}

#[r2e_core::test]
async fn filtering_hides_scoped_registry_members_added_before_the_mount() {
    let router = app(true, Added::BeforeMount).await;
    assert_eq!(sees(&router, &["mcp:read"]).await, (false, false));
    assert_eq!(sees(&router, &["mcp:read", "mcp:write"]).await, (true, true));
}

#[r2e_core::test]
async fn without_filtering_scoped_registry_members_added_after_the_mount_are_listed() {
    let router = app(false, Added::AfterMount).await;
    assert_eq!(sees(&router, &["mcp:read"]).await, (true, true));
}

#[r2e_core::test]
async fn without_filtering_scoped_registry_members_added_before_the_mount_are_listed() {
    let router = app(false, Added::BeforeMount).await;
    assert_eq!(sees(&router, &["mcp:read"]).await, (true, true));
}
