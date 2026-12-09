---
topic: mcp-server
features: mcp (`### In-process (loopback) transport`: mcp-loopback; `app.mcp()` test client: mcp-testing)
tokens: ~16200
requires: guards, security
---

## MCP Server (Model Context Protocol)

### TL;DR

- Enable feature `mcp`; declare the service with `#[controller]` +
  `#[routes]` (the SAME impl macro as HTTP — an impl whose methods carry
  `#[tool]`/`#[resource]`/`#[prompt]`/`#[completion]` is an MCP service) and
  register it with `.register_mcp_service::<T>()` after `build_state()` (deps
  and config keys are checked there). `#[mcp_routes]` (r2e ≤ 0.10) no longer
  exists: rename it to `#[routes]`, same arguments and members.
- Install the `McpServer::new()` plugin (endpoint `/mcp` by default);
  everything else is `mcp.*` config, which builder methods override.
- One marker per method: `#[tool]`, `#[resource(uri = …)]` (fixed URI, no
  `Params<T>`), `#[prompt]`. Doc comments become the descriptions the agent
  reads.
- A member takes `&self` plus at most one of `Params<T>` (typed arguments →
  `inputSchema`, needs `Deserialize + JsonSchema + ObjectParams`),
  `ToolCall`/`ResourceCall`/
  `PromptCall`, `CancelToken`, `McpSession`, `Progress`, `McpClient<'_>`;
  `#[completion]` providers take `Completion`.
  Beans and config go on the struct, never as parameters.
- Return `Json<T>` for structured output (`structuredContent` + `outputSchema`),
  `String`/`&str`/`()`, `CallToolResult`, or `Result<_, E: Into<McpError>>`;
  `McpError::tool(...)` is an agent-readable `isError` result, other variants
  become JSON-RPC errors; `McpError::rpc(code, message, data)` is a JSON-RPC
  error sent as written.
- A `#[derive(ApiError)]` error works as is: `-> Result<X, AppError>`,
  mapped by its HTTP status (409/429 → `isError`, else JSON-RPC errors).
- Guards, interceptors and `#[roles]` are the same HTTP machinery and work on
  all three families (see llm/guards.md); per-member scopes are
  `#[tool(scopes = "…")]` (ALL) or `any_scopes` (at least one).
- Read the caller with `#[inject(identity)]` on a member parameter (or
  `Option<…>`): extracted through `FromRequestPartsVia` exactly like an HTTP
  route's identity. Under `mcp.auth` the type is `McpPrincipal`
  (`principal.user` is the caller), not `AuthenticatedUser`.
- `McpServer` mounts `/mcp` in the Routes stage: app `add_layer` layers
  (HttpTrace, metrics, app CORS/auth) wrap it. An app CORS layer must allow
  `authorization, content-type, mcp-protocol-version, mcp-session-id,
  last-event-id` and expose `mcp-session-id, www-authenticate`.
- A duplicate tool name, fixed resource URI, URI template or prompt name across
  services is a **boot panic**.
- One type exposes one port: a `#[routes]` impl with MCP members is an
  `McpService`, one with HTTP routes a `Controller`, and MCP members next to
  HTTP routes are a compile error. Serve both ports with two adapter types over
  the same beans (see "One port per type").
- Per-session lists: `#[routes(group = "git", opt_in)]` hides a service
  until a session enables it; a member parameter `session: McpSession` lets a
  tool `enable_group`/`add_tool(DynamicTool::…)`; `McpServer::session_init::<T>()`
  shapes the list from the opening request; the `McpSessions` bean reaches
  live sessions by subject or `SessionId`. Hidden = unknown (not callable).
- Endpoint-wide dynamic members: inject the `McpRegistry` bean and
  `add_tool`/`upsert_tool`/`remove_tool` (same for resources and prompts, or
  `edit(|e| …)` for one atomic batch) — every session and sessionless caller
  serves them, one `list_changed` per touched family, no per-session work.
  Precedence: catalog > session-private > registry; a catalog key is never
  overridable. The endpoint is mounted even with no MCP service registered.
- Dynamic members take groups too (`DynamicTool::….group("git")` /
  `.opt_in_group("git")`), switched per session like a catalog group. For a
  per-**request** decision (tenant, plan, a role that changes mid-session,
  `mcp.stateless`), install `McpServer::view_filter::<T>()`: `T:
  McpViewFilter` is asked about every member on every list and lookup; a
  member it hides answers like an unknown one.
- Extension JSON-RPC methods (`skills/list`, a vendor method): a
  `#[method(name = "…")]` member of the same `#[routes]` impl, advertised
  with `McpServer::with_extension(id, settings)` (`capabilities.extensions`).
- `#[tool(meta = meta!({ … }))]` (also `#[resource]`/`#[prompt]`,
  `DynamicTool::meta`) puts a free-form `_meta` on the list entry (MCP Apps:
  `_meta.ui.resourceUri`). `ToolCall::session_id()` is the transport's
  `Mcp-Session-Id` (`None` sessionless).
- Auth: set `server.public-url` + `mcp.auth.issuer` (any OIDC IdP) and the rest
  is discovered; `mcp.auth.basic.{username,password}` adds (or stands in for)
  HTTP Basic; with no `mcp.auth` section the server is unauthenticated.
- Set `mcp.allowed-hosts` behind a proxy or public hostname (the default
  accepts loopback `Host` headers only); tests boot with `pin_mcp_validator`
  **before** `load_config` (feature `mcp-testing`).

Requires feature: `mcp`. Exposes tools, resources and prompts to MCP clients (Claude, MCP Inspector,
agents) over MCP's streamable-HTTP transport, with the same DX as HTTP
controllers: `#[inject]`, `#[config]`, guards (the SAME `Guard<I>` machinery
HTTP uses — `#[guard(...)]` works on tools), interceptors, typed config,
graceful shutdown, sharded serving. rmcp is the wire only — R2E dispatches
tools itself; no rmcp type appears in user code.

```rust
use r2e::prelude::*;                       // Params, ToolCall, McpError, McpServer, AppBuilderMcpExt (feature `mcp`)
use schemars::JsonSchema;

#[derive(serde::Deserialize, JsonSchema, ObjectParams)]   // ObjectParams: named-struct marker Params<T> requires
pub struct AddIn {
    /// Left operand.                      // doc comments → JSON-Schema property descriptions
    pub a: f64,
    pub b: f64,
}

#[derive(serde::Serialize, JsonSchema)]
pub struct AddOut { pub value: f64 }

#[controller]                              // same attribute as HTTP: #[inject]/#[config] fields
pub struct MathTools {
    #[inject] calc: CalcService,
}

#[routes]
#[intercept(Logged::info())]               // impl-level interceptor wraps every tool
impl MathTools {
    /// Add two numbers.                   // doc comment → tool description shown to the agent
    #[tool(read_only, idempotent)]         // annotations: read_only/destructive/idempotent/open_world/name/title/meta
    async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut> {
        Json(AddOut { value: self.calc.add(p.a, p.b) })
    }

    /// Divide `a` by `b`.
    #[tool(name = "divide")]               // wire name override
    async fn div(&self, Params(p): Params<AddIn>) -> Result<Json<AddOut>, McpError> {
        self.calc.divide(p.a, p.b).map(|value| Json(AddOut { value }))
            .ok_or_else(|| McpError::tool("division by zero"))   // agent-readable isError result
    }

    /// Clear state. Requires the `x-api-key` header.
    #[tool(destructive)]
    #[guard(ApiKeyGuard)]                  // real Guard<I> — reads transport request headers
    async fn clear(&self, call: ToolCall) -> String {            // ToolCall: raw args, HTTP parts, request id, CancelToken
        format!("cleared (request {})", call.request_id)
    }
}
# fn main() {}
```

```rust
use r2e::prelude::*;                       // McpServer + AppBuilderMcpExt are in the prelude (feature `mcp`)

# async fn __doc(b: AppBuilder) -> impl Sized {
# let b = b.register::<CalcService>();   // the bean MathTools injects
b.plugin(McpServer::new()                  // endpoint at `/mcp` by default
        .with_name("my-server")            // advertised serverInfo (defaults: CARGO_PKG_NAME/VERSION)
        .with_instructions("..."))
 .build_state().await
 .register_mcp_service::<MathTools>()      // deps + config keys checked at compile time here
# }
```

Tool signatures — `&self` plus at most one of each: `Params<T>` (typed
arguments; `T: Deserialize + JsonSchema + ObjectParams` becomes the
`inputSchema`), `ToolCall`
(raw arguments, HTTP request parts, JSON-RPC id, cancellation token),
`CancelToken`, `Progress` (`notifications/progress` reporter), `McpClient<'_>`
(elicitation). Returns: `String`/`&str`/`()`, `Json<T: Serialize + JsonSchema>`
(dual-encoded: `structuredContent` + JSON text, advertises `outputSchema`),
`CallToolResult`, or `Result<_, E: Into<McpError>>`. `McpError::tool(...)` →
`isError: true` result the agent can read; other variants map to JSON-RPC
errors (bad args → -32602, unknown tool → -32601). A guard or identity
`Rejection` becomes `McpError::from(rejection)` by kind: `Unauthenticated` →
`Unauthorized` and `Forbidden` → `Forbidden` (-32600, `data` `"unauthorized"` /
`"forbidden"`), `NotFound` → `NotFound` (-32002), request-shape kinds →
`InvalidParams` (-32602), `Internal`/`Unavailable`/`Timeout` → `Internal`
(-32603), `Conflict`/`RateLimited` → `McpError::tool(..)` carrying the details.
Beans/config go on the struct, never as parameters.

**A domain error shared with HTTP** — a member declared `-> Result<X, E>`
may use a `#[derive(ApiError)]` enum as `E`, no `From` to write (example:
llm/error-handling.md, "One domain error, every port"). It is mapped by its
HTTP status through the kind table above: 409/429/405 → `isError` result on a
tool, everything else a JSON-RPC error; the message is the HTTP body's. By
hand: `.map_err(r2e::r2e_mcp::http_error_to_mcp)?`.

**A JSON-RPC error of your own** — when the named variants' fixed codes do
not fit (an application code in your own range, a structured `data` payload,
an error received from another JSON-RPC peer and relayed):

```rust,ignore
// code, message, optional `data` — sent to the client as written
Err(McpError::rpc(-32050, "quota exceeded", Some(json!({ "retry_after_secs": 30 }))))
// or a finished `ErrorData` (`r2e::r2e_mcp::ErrorData`, rmcp's type): `?` converts it
Err(McpError::Rpc(error_data))
```

`McpError::Rpc` is never rewritten: code, message and `data` reach the client
unchanged, from a tool (a JSON-RPC error, not an `isError` result), a
resource, a prompt, a `#[method]` or a completion provider, catalog and
dynamic members alike, on every transport. Prefer the named variants when one
fits — clients key on the standard codes.

Resources and prompts — the same impl block can carry the two other MCP
member families (one marker per method):

```rust
# #[controller]
# pub struct MathTools { #[inject] log: CallLog }
#[routes]
impl MathTools {
    /// The call log, one entry per line.  // doc comment → description
    #[resource(uri = "r2e://calc/call-log", mime_type = "text/plain")]   // uri REQUIRED, fixed (no templates)
    async fn call_log(&self) -> String { self.log.entries().join("\n") }

    /// Walk the agent through a division.
    #[prompt(name = "explain_division")]   // Params<T> schema → advertised prompt arguments
    async fn explain(&self, Params(p): Params<AddIn>) -> String {
        format!("Divide {} by {} using the `divide` tool.", p.a, p.b)
    }
}
# fn main() {}
```

`#[resource(uri, name, title, description, mime_type, ttl, cache_scope, scopes, any_scopes)]`:
no `Params<T>` (`resources/read` carries no arguments); `ResourceCall` instead
of `ToolCall`; returns `String`/`&str` (text with the declared MIME type),
`Json<T>` (`application/json`), `ResourceContents`/`Vec<ResourceContents>`,
`ResourceRead<T>` / `ReadResourceResult` (the result's own fields — below), or
`Result<_, E: Into<McpError>>`. `#[prompt(name, title, description, scopes,
any_scopes)]`: `Params<T>` drives deserialization AND the advertised
`arguments` (requiredness + doc-comment descriptions; MCP argument values are
strings — prefer string-typed fields); `PromptCall` instead of `ToolCall`;
returns `String`/`&str` (one `user` message), `PromptMessage`/`Vec<PromptMessage>`,
`GetPromptResult`, or `Result`. Any of the three families wraps its return in
`WithMeta::new(value, meta!({..}))` to set the result's `_meta`. Resource URIs and prompt names are global
across services (duplicate = boot panic, like tool names). Capabilities are
advertised only for non-empty families. Resources/prompts have NO in-result
error plane: `McpError::tool(...)` degrades to JSON-RPC -32603 (message
preserved); unknown resource URI → -32002, unknown prompt name → -32602.
Guards/interceptors/scopes/roles work identically on all three families, and
`resources/list`, `resources/templates/list` and `prompts/list` are filtered by
caller access like `tools/list`.

Cache fields of `resources/read` — `ttlMs` (how long the client may keep the
result) and `cacheScope` (`private`: the contents depend on the caller). Three
levels, pick the lowest that fits:

1. **Fixed values → the attribute**: `ttl = "30s"` (duration string — `ms`,
   `s`, `m`, `h`, `d`, combinable — or whole seconds, `ttl = 30`) and
   `cache_scope = "public" | "private"`. On a dynamic resource:
   `DynamicResource::ttl(Duration)` / `.cache_scope(CacheScope)`.
2. **Computed per read → `ResourceRead`**: wrap any resource return (it keeps
   its conversion: requested URI, declared MIME type). What it sets overrides
   the attribute, field by field.
3. **Escape hatch → the whole `ReadResourceResult`**, sent as written (fields
   it leaves unset still take the attribute's values).

A resource that declares or sets none of them sends neither field.
`DynamicResource::handler` accepts the same return types. The result's `_meta`
is `WithMeta` (all three families), not a `ResourceRead` field.

```rust
# use r2e::prelude::*;
use std::time::Duration;
use r2e::r2e_mcp::{CacheScope, ReadResourceResult, ResourceContents};

# #[controller]
# pub struct SkillResources;
#[routes]
impl SkillResources {
    /// Declared once: every read is fresh for 30 s and private to the caller.
    #[resource(uri = "skill://{name}/SKILL.md", mime_type = "text/markdown",
               ttl = "30s", cache_scope = "private")]   // → "ttlMs": 30000, "cacheScope": "private"
    async fn skill(&self, call: ResourceCall) -> String {
        format!("# {}", call.variables["name"])
    }

    /// Computed per read: `ResourceRead` (in the prelude) overrides the
    /// attribute; `WithMeta` (in the prelude) adds the result's `_meta`.
    #[resource(uri = "skill://{name}/CHANGELOG.md", cache_scope = "private")]
    async fn changelog(
        &self,
        call: ResourceCall,
    ) -> Result<WithMeta<ResourceRead<String>>, McpError> {
        let body = format!("# {} changes", call.variables["name"]);
        Ok(WithMeta::new(
            ResourceRead::new(body).ttl(Duration::from_secs(5)),
            meta!({ "rev": 7 }),                   // → result "_meta"
        ))
    }

    /// The raw result, sent as written (contents built by hand).
    #[resource(uri = "skill://index")]
    async fn index(&self, call: ResourceCall) -> ReadResourceResult {
        ReadResourceResult::new(vec![ResourceContents::text("deploy", call.uri)])
            .with_ttl_ms(30_000)
            .with_cache_scope(CacheScope::Private)
    }
}
# fn main() {}
```

Progress — a `Progress` parameter (any family; also `ToolCall::progress`)
reports `notifications/progress` on the request's own stream:

```rust
# #[controller]
# pub struct Indexer;
#[routes]
impl Indexer {
    /// Reindex everything.
    #[tool]
    async fn reindex(&self, progress: Progress) -> String {
        for step in 1..=3 {
            progress.report(step as f64, Some(3.0), Some("indexing")).await;   // no-op without a client progressToken
        }
        "done".into()
    }
}
# fn main() {}
```

`report` is infallible and advisory: non-increasing values are dropped (spec:
strictly increasing), nothing is sent unless the request carried
`_meta.progressToken` (`progress.is_requested()`), and reports after the member
returns are dropped. Works under `json-response` (the reply switches to SSE).

Elicitation — an `McpClient<'_>` parameter (any family; also
`ToolCall::client()`) asks the user for input mid-call:

```rust
#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Confirm {
    /// Really wipe the index?
    confirmed: bool,
}
# #[controller]
# pub struct Wiper;
#[routes]
impl Wiper {
    /// Wipe the index after asking the user.
    #[tool]
    async fn wipe(&self, client: McpClient<'_>) -> Result<String, McpError> {
        if !client.supports_elicitation() {
            return Err(McpError::tool("this client cannot confirm"));
        }
        // "confirm" names the question within this call; ElicitError → tool error via `?`
        match client.elicit::<Confirm>("confirm", "Wipe the whole index?").await? {
            Elicited::Accept(Confirm { confirmed: true }) => Ok("wiped".into()),
            Elicited::Accept(_) | Elicited::Decline | Elicited::Cancel => Ok("kept".into()),
        }
    }
}
# fn main() {}
```

`T` must be a flat object of primitive properties (else `ElicitError::InvalidSchema`,
nothing sent). URL mode: `client.elicit_url(message, url, elicitation_id)` →
`Elicited<()>`. Waits `mcp.elicitation-timeout-secs` (300) then `Timeout`;
call cancellation → `Cancelled`. `McpClient` borrows the call — it cannot be
moved into a spawned task. Live elicitation needs an MCP session: under
`mcp.stateless` it fails fast with `ElicitError::NoChannel`.

Sessionless 2026-07-28 clients are served by multi-round-trip requests (MRTR)
when `mcp.request-state-key` (≥ 32 bytes, else boot error; builder
`McpServer::with_request_state_key`) is set — without it `elicit` is
`NoChannel` for them. Same member code, different execution: an unanswered
`elicit(key, …)` returns `Err(ElicitError::InputRequired)` (propagate it with
`?`), the call is answered `input_required` with the questions by key, the
client retries the same request with its answers, and **the member runs again
from the top** — `elicit(key, …)` then returns the answer. Rules: ask first,
act after (code before the last `elicit` runs once per round); one distinct
key per `elicit` site (`format!("item-{id}")` in a loop; `elicit_url` uses its
`elicitation_id`); to ask several questions in one round call every `elicit`
before the first `?`. State is signed (not encrypted), bound to
caller + member + arguments, expires after `mcp.elicitation-timeout-secs`;
`mcp.mrtr-max-rounds` (10) caps the rounds.

Completion — `completion/complete` for prompt arguments and resource-template
variables: a `#[completion]` method, wired by `complete(arg = "method")`:

```rust
#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct ReviewArgs {
    pub lang: String,
}
# #[controller]
# pub struct Reviewer;
#[routes]
impl Reviewer {
    /// Review code in a language.
    #[prompt(complete(lang = "languages"))]
    async fn review(&self, Params(args): Params<ReviewArgs>) -> String {
        format!("Review this {} code.", args.lang)
    }

    /// A file.
    #[resource(uri = "files://{dir}/{name}", complete(dir = "dirs", name = "file_names"))]
    async fn file(&self, call: ResourceCall) -> String {
        format!("{}/{}", call.variables["dir"], call.variables["name"])
    }

    #[completion]
    async fn languages(&self, c: Completion) -> Vec<String> {
        ["python", "ruby", "rust"].into_iter().filter(|l| l.starts_with(&c.value)).map(String::from).collect()
    }

    #[completion]
    async fn dirs(&self, _c: Completion) -> Vec<String> {
        vec!["docs".into(), "src".into()]
    }

    #[completion]
    async fn file_names(&self, c: Completion) -> Completions {
        match c.context.get("dir").map(String::as_str) {   // other variables the client already resolved
            Some("docs") => Completions::new(["guide.md"]),
            _ => Completions::empty(),
        }
    }
}
# fn main() {}
```

`Completion` fields: `reference` (`CompletionRef::Prompt(name)` /
`CompletionRef::Resource(uri_template)`, `#[non_exhaustive]`), `argument`
(the argument or template variable being completed), `value` (typed so far),
`context` (`BTreeMap<String, String>` of already-resolved arguments).
Provider params: `Completion`, `CancelToken`, `#[inject(identity)]` only (no
`Progress`/`McpClient`/`McpSession`). Returns `Vec<String>`, `Completions`
(`total`/`has_more`) or `Result<_, E: Into<McpError>>` (Err → JSON-RPC error).
Capped at 100 values (`hasMore` + `total` set when truncated). Compile errors:
unknown provider, unknown template variable, `complete` on a fixed URI or a
prompt without `Params<T>`, unwired `#[completion]`. The referenced member's
scopes/roles/groups apply (hidden = `unknown completion reference`), but its
custom guards/interceptors do NOT run — guard and rate-limit the
`#[completion]` method itself. Dynamic: `DynamicPrompt::with_completion(arg, f)`
/ `DynamicResource::with_completion(var, f)`.

Sampling, roots and logging (deprecated by SEP-2577) are NOT implemented — no
API, no capability.

### One port per type

A `#[routes]` impl exposes ONE port, inferred from its members. MCP members
(`#[tool]`/`#[resource]`/`#[prompt]`/`#[completion]`) next to HTTP routes are a
compile error. To expose the same capability over HTTP and MCP, write one
adapter type per port over the same bean — the bean holds the logic, each
adapter keeps its port's native types:

```rust
use r2e::prelude::*;

#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct Operands { pub a: f64, pub b: f64 }

#[controller(path = "/api/calc")]
pub struct CalcController {                // HTTP adapter
    #[inject] calc: CalcService,
}

#[routes]
impl CalcController {
    /// `GET /api/calc/add/{a}/{b}`
    #[get("/add/{a}/{b}")]
    async fn add(&self, Path((a, b)): Path<(f64, f64)>) -> String {
        self.calc.add(a, b).to_string()
    }
}

#[controller]
pub struct CalcTools {                     // MCP adapter
    #[inject] calc: CalcService,
}

#[routes]
impl CalcTools {
    /// Add two numbers.
    #[tool(read_only)]
    async fn add(&self, Params(p): Params<Operands>) -> String {
        self.calc.add(p.a, p.b).to_string()
    }
}

# async fn __doc(b: AppBuilder) -> impl Sized {
# let b = b.register::<CalcService>();
b.plugin(McpServer::new())
    .build_state().await
    .register_controller::<CalcController>()   // the HTTP port
    .register_mcp_service::<CalcTools>()       // the MCP port
# }
# fn main() {}
```

- Each adapter has its own decorators: `#[guard]`/`#[roles]`/`#[intercept]`
  on `CalcTools` apply to its MCP members only. Keep shared state in a bean.
- `#[pre_guard]`/`#[middleware]`/`#[layer]` are HTTP-only: a compile error on
  an MCP impl.
- `#[routes(group = "…", opt_in)]` applies to MCP members only (compile error
  on an impl with no MCP member).

Config under `mcp.*` (all optional; builder methods override config):
`path` (default `/mcp`), `enabled` (true), `name`/`version`/`instructions`,
`sse-keep-alive-secs` (15; 0 disables), `stateless` (false),
`json-response` (false; stateless only), `max-protocol-version` (unset = every
rmcp-known revision; else `server/discover`, `initialize` and the `_meta`
version gate (-32022) stop at that revision; unknown values fail at boot;
builder `McpServer::max_protocol_version(ProtocolVersion::V_2025_11_25)`),
`elicitation-timeout-secs` (300), `request-state-key` (unset = no MRTR),
`mrtr-max-rounds` (10),
`session.idle-timeout-secs` (300; 0 = never; an HTTP session idle this long
is closed and its next request answered 404 — SSE pings do not count, so set it
above the longest tool call; builder `McpServer::with_session_idle_timeout`),
`session.store-ttl-secs` (1800; 0 = boot error; only with a session store: an
`McpSessionStore` — `load`/`store`/`delete` over opaque bytes + TTL — set by
`McpServer::with_session_store(store)` or provided as an `Arc<dyn
McpSessionStore>` bean; `InMemoryMcpSessionStore` for dev/tests. The
handshake + subject is written at `initialize` and re-armed at half-life; a
request on a session this process does not hold — restart, idle eviction,
another instance — restores it for the exact same subject only (anonymous
≠ authenticated; app identities without a subject leave it unbound)
(`SessionInit::is_restored()` in `McpSessionInit`); dynamic members,
subscriptions and the SSE stream are lost; stateless + store = boot error;
builder `McpServer::with_session_store_ttl`),
`page-size` (unset/0 = unpaginated; else `*/list` pages + `nextCursor`, a
stale or replayed cursor → -32602),
`allowed-hosts` (DNS-rebinding
protection — REQUIRED behind a proxy/public hostname; default accepts loopback
`Host` headers only; an empty list or entry fails at boot), `allowed-origins`,
`max-request-body-bytes`.

Logs: `McpServer` contributes `r2e::r2e_mcp::rmcp_noise()` (a `Vec<Suppress>`
dropping rmcp's known-benign ERRORs, e.g. a stateless client disconnecting
first) to the subscriber `build_state()` installs. An app that installs **its
own** `tracing` subscriber must add `.with(r2e::r2e_mcp::rmcp_noise())` to it
(and set `tracing.enabled: false`) — R2E cannot add layers to an installed
subscriber and only logs one WARN naming `McpServer`.

Sharded serving (`server.workers`) shares one session map across workers;
graceful shutdown terminates live SSE streams. Test with `app.mcp()` (feature
`mcp-testing`, see *Testing* under MCP auth below); raw HTTP is a POST of the
JSON-RPC envelope to `/mcp` with `accept: application/json, text/event-stream`
(responses are SSE `data:` events).

### In-process (loopback) transport (feature `mcp-loopback`)

The same MCP port, a second inbound transport: open a session from inside the
process (an agent loop calling the app's own tools) without the network stack.
Enable facade feature `mcp-loopback` (r2e-mcp `loopback`; compiles rmcp's
client role, no new crate) and inject the `McpLoopback` bean the plugin
provides. A loopback session IS a session: `McpSessions::get(id)`,
`ToolCall::session_id()`, guards, `#[roles]`, `#[tool(scopes)]`,
`McpSessionInit` and session-private members all apply, exactly as over HTTP.

```rust
use r2e::prelude::*;
use r2e::r2e_mcp::{CallToolRequestParams, LoopbackIdentity, McpLoopback};

/// One agent thread = one session (a caller-chosen id) under one identity.
async fn run_thread(
    loopback: &McpLoopback,
    thread_id: &str,
    user: AuthenticatedUser,            // already resolved by the caller
) -> Result<String, Box<dyn std::error::Error>> {
    let me = McpPrincipal::trusted(user, ["mcp:read".to_string()]);
    let session = loopback
        .connect(format!("thread-{thread_id}"), LoopbackIdentity::Principal(me))
        .await?;                        // identity resolved ONCE, here
    let tools = session.list_all_tools().await?;
    let result = session.call_tool(CallToolRequestParams::new("add")).await?;
    session.close().await;              // or drop it: the server side ends
    Ok(format!("{} tools; first result: {:?}", tools.len(), result.content))
}
```

- `connect(id, identity)` → `LoopbackSession` (derefs to rmcp's
  `RunningService<RoleClient, ()>`: `list_all_tools`, `call_tool`,
  `read_resource`, `get_prompt`, …). Errors (`LoopbackError`): `NotMounted` (`mcp.enabled =
  false`, or before/after the router exists), `Stateless` (`mcp.stateless`),
  `InvalidSessionId` (empty / not header-safe), `SessionInUse` (a live
  session already holds the id — free again the moment it is closed,
  dropped or its connect cancelled, even while an `McpSession` handle from
  `McpSessions::get` is still held),
  `Unauthorized` (bearer refused, scopes missing, or `Anonymous` under
  `mcp.auth`), `Rejected(status, body)` (a service's struct-level
  `#[inject(identity)]`/`#[inject(request)]` refused the synthesized
  request), `Handshake`.
- Identities: `LoopbackIdentity::Anonymous` (no `mcp.auth` only),
  `Bearer(token)` (validated by the plugin's `McpTokenValidator`, same
  `required-scopes` floor as HTTP; without `mcp.auth` the plugin validates
  nothing and deposits no principal — a service's own struct-level identity
  scope may still authenticate the forwarded header) and
  `Principal(McpPrincipal::trusted(user, scopes))` — a caller that already
  resolved the user; the process vouches for it (`token_hash` 0). A principal
  is visible to members as `McpPrincipal` (`#[inject(identity)]`), binds the
  session to its `sub` (`McpSessions::for_subject`) and drives
  `#[roles]`/scopes like a bearer.
- Request extensions: `loopback.session(id).identity(..).extension(value)
  .connect().await?` (`connect(id, identity)` is the short form without
  extensions) attaches typed values to the request parts **every** message of
  the session carries — what an upstream HTTP layer would have put in
  `request.extensions_mut()`. They read exactly as over HTTP:
  `ToolCall::extension::<T>()`, `SessionInit::extension`, `McpView::extension`,
  an `#[inject(request)]` field, a guard's parts, `ExtensionTenantResolver`.
  One value per type (`T: Clone + Send + Sync + 'static`); an `McpPrincipal`
  passed there is dropped — identity only comes from `.identity(..)`.
  There is no way to add **headers** to a loopback session, by decision:
  extensions are the one carrier of caller context (typed, unreachable from
  the network). `app.mcp()` has the same `.extension(value)` in tests.
- A session id you do not choose: `loopback.session_auto().identity(..)
  .extension(ThreadId(id)).connect().await?` — the endpoint draws the id (a
  random v4 UUID from the generator of HTTP session ids: unguessable, never
  shared with a live session — one draw per connect, a taken id is
  `SessionInUse` like a chosen one), read back with `session.id()`. Use it whenever
  the id that matters to handlers (a chat thread, a service key) may be
  carried by several live sessions at once, e.g. a tool that calls back into
  the thread carrying it: an id names ONE live session (`SessionInUse`
  otherwise). Carry the logical id as an extension
  (`call.extension::<ThreadId>()`); do not fabricate unique ids
  (`"{thread}#{n}"`) and do not use `session(id)` with an id that can be
  reopened while held.
- The synthesized request is `POST {mcp.path}` with `Mcp-Session-Id` and,
  for `Bearer(token)`, `Authorization: Bearer {token}` (with or without
  `mcp.auth`; a token that is not a valid header value is `Unauthorized`);
  a service whose struct-level scope reads any other header is `Rejected`
  at connect — keep such identities HTTP-only or make the field
  `Option<…>`.
- Loopback ids never reach HTTP's session table: to HTTP a loopback id is
  an unknown id (404) once a request gets as far as the session lookup —
  `mcp.auth`, request scopes and the transport's own request validation
  (`Accept`, `Content-Type`) still answer first. App shutdown cancels live
  loopback sessions with the HTTP ones.
- In tests: prefer `app.mcp()` (`r2e::r2e_mcp::testing::McpTestExt`, feature
  `mcp-testing`), which wraps this transport. By hand:
  `app.bean_context().try_get::<McpLoopback>()` before `build()`, connect
  after it (the endpoint mounts in the Routes stage).

### Dynamic members — per-session lists

Every session starts from the boot-time catalog; groups, a session handle and
session-private members change what ONE session sees; the `McpRegistry` bean
changes what EVERY session sees. Typed `#[routes]` MCP members stay
compile-checked; the dynamism is *which* members a caller sees.

```rust
#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct TableIn { pub table: String }

#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct QueryIn { pub sql: String }

#[controller]
pub struct GitTools;

#[routes(group = "git", opt_in)]      // whole service in group "git", hidden until enabled
impl GitTools {
    /// Working tree status.
    #[tool]
    async fn git_status(&self) -> &'static str { "clean" }
}

#[controller]
pub struct Toolbox;

#[routes]
impl Toolbox {
    /// Reveal the git tools to this session.
    #[tool]
    async fn enable_git(&self, session: McpSession) -> Result<&'static str, McpError> {
        session.enable_group("git")?;      // + notifications/tools/list_changed
        Ok("git tools enabled")
    }

    /// Create a session-private query tool for one table.
    #[tool]
    async fn open_table(&self, Params(p): Params<TableIn>, session: McpSession) -> Result<String, McpError> {
        let name = format!("query_{}", p.table);
        session.add_tool(
            DynamicTool::new(name.clone())
                .description("Run a read-only query")
                .scopes(&["db:read"])                     // same scope/role gates as #[tool]
                .handler(|q: QueryIn, _call: ToolCall| async move { format!("ran {}", q.sql) }),
        )?;                                               // name collision → Err, never a panic
        Ok(name)
    }

    /// Per-member group, visible by default (no `opt_in`).
    #[tool(group = "admin")]
    async fn stats(&self) -> &'static str { "42" }
}

#[derive(Clone)]
pub struct RoleToolsets;

impl McpSessionInit for RoleToolsets {
    async fn init(&self, s: &SessionInit) -> Result<SessionToolset, McpError> {
        let toolset = SessionToolset::new().enable_if(s.has_role("dev"), "git");
        // "admin" is on by default (no `opt_in`): switch it off for non-admins.
        Ok(if s.has_role("admin") { toolset } else { toolset.disable("admin") })
    }
}

# async fn __doc(b: AppBuilder) -> impl Sized {
b.provide(RoleToolsets)                                    // the hook is a bean
    .plugin(McpServer::new().session_init::<RoleToolsets>())
    .build_state().await
    .register_mcp_service::<GitTools>()
    .register_mcp_service::<Toolbox>()
# }
# fn main() {}
```

- Groups: `#[routes(group = "…")]` (service) or `#[tool|resource|prompt(group
  = "…")]` (member, overrides); `opt_in` = hidden until enabled (needs a
  `group` — compile error otherwise). No group = always visible (existing apps
  unchanged).
- Dynamic members join groups the same way: `DynamicTool::new(..).group("git")`
  (on by default) or `.opt_in_group("git")` (hidden until enabled), same on
  `DynamicResource`/`DynamicPrompt`, session-private or in `McpRegistry`. The
  name may be a catalog group or a new one; one name has ONE `opt_in` value
  across the catalog, the session's members and the registry
  (`McpMemberError::GroupMismatch` otherwise). Group state is per session,
  also for registry members: `enable_group` in one session reveals the
  registry's members of that group to that session only.
  `enable_group`/`disable_group` on a name no member declares is
  `McpMemberError::UnknownGroup`; in one `SessionToolset`, members are added
  before groups are switched, so a batch can add a member and enable its group.
- A hidden or foreign member answers **exactly like an unknown one** (tool
  -32601, resource -32002, prompt -32602); scope/role filtering still applies
  on top, to private members too.
- `McpSession` (at most one per member; also `ToolCall::session`,
  `ResourceCall::session`, `PromptCall::session`): `enable_group`,
  `disable_group`, `add_tool`/`remove_tool`, `add_resource`/`remove_resource`
  (`DynamicResource::new(uri, name).handler(|call: ResourceCall| async { … })`),
  `add_prompt`/`remove_prompt` (`DynamicPrompt::new(name).handler(|p: T, call:
  PromptCall| …)`), `apply(SessionToolset)` (batched, one notification),
  `is_group_enabled`, `groups()` (catalog groups, then dynamic ones),
  `has_tool`, `subject`, `notify_list_changed()` (re-announce all three lists
  when a `McpViewFilter`'s inputs changed). A private member cannot shadow a
  catalog name, even a hidden one.
- `McpSessionInit::init` runs once per session, lazily on its first request
  (`SessionInit`: `principal`, `subject`, `has_role`, `has_scope`,
  `identity::<T>()`, `header`, `parts`); `Err` fails that request and is
  retried. A missing hook bean is a boot panic.
- `McpSessions` (plugin-provided bean — `#[inject] sessions: McpSessions`):
  `get(&session_id)`, `for_subject(sub)`, `all()`, `len()`; each item is an
  `McpSession`. Use it from an admin route or a `#[consumer]` to change a live
  user's toolset. `ToolCall::session_id()` / `ResourceCall` / `PromptCall` /
  `McpSession::id()` give the transport `SessionId` (`Mcp-Session-Id`;
  `None` for sessionless or hand-built calls, and in `SessionInit` during the
  `initialize` handshake that mints it).
- Sessions are **bound to the principal that opened them**: under `mcp.auth`,
  the same session id with another token's subject gets HTTP `404` (identical
  to an unknown session) on `POST`, SSE `GET` and `DELETE`.
- All three families are always advertised with `listChanged: true`, plus
  completion, stateless or not: `McpRegistry` can add a member of any family
  at any time.
- Modern `subscriptions/listen` acknowledges URI interests, then runs the
  async session-init hook before delivering updates. Each update must match
  a resource in the initialized view and the caller's scope/role requirements;
  unknown or unauthorized URI interests receive no updates. Legacy
  `resources/subscribe` refuses an unauthorized URI exactly like an unknown
  one (`-32002`), and invalidates delivery when the URI disappears or resolves
  to a replacement route. A replacement requires a new `resources/subscribe`,
  with a fresh access check.
- Pushing updates: inject the `McpResourceUpdates` bean (provided by the
  `McpServer` plugin; in the prelude), change the backing data, then
  `updates.notify(uri)` → `usize` (live session listeners; 0 is normal).
  Only sessions subscribed to that exact URI get
  `notifications/resources/updated`. `McpServer::with_resource_updates(u)`
  supplies your own handle when you need it before the graph is built.
- Typed dynamic tool/prompt handlers retain the original arguments in
  `ToolCall.arguments` / `PromptCall.arguments` alongside their typed input.
- `mcp.stateless: true`: groups, `session_init` and `McpRegistry` work
  (recomputed per request); a member taking `McpSession` is a **boot panic**
  (mutations would not outlive the request).

#### Per-request view filter — `McpViewFilter`

Groups and `session_init` shape a session **once**; a view filter decides on
**every** request, from the request itself. Use it when visibility follows
something that is not session state: a tenant or plan read from a request
extension, a right that can change mid-session, or `mcp.stateless`.

```rust
/// What an upstream layer (or a loopback `.extension(..)`) put on the request.
#[derive(Clone)]
pub struct Plan { pub beta: bool }

#[derive(Clone)]
pub struct PlanFilter;

impl McpViewFilter for PlanFilter {
    fn visible(&self, member: McpMember<'_>, view: &McpView<'_>) -> bool {
        // Members tagged `_meta.beta` exist only for beta plans.
        let beta_only = member.meta().is_some_and(|meta| meta.contains_key("beta"));
        !beta_only || view.extension::<Plan>().is_some_and(|plan| plan.beta)
    }
}

# async fn __doc(b: AppBuilder) -> impl Sized {
b.provide(PlanFilter)                                      // the filter is a bean
    .plugin(McpServer::new().view_filter::<PlanFilter>())
    .build_state().await
# }
# fn main() {}
```

- `visible` is asked about every member the session would otherwise serve —
  catalog, session-private and registry, all three families — on every list
  **and** every lookup: a hidden member answers exactly like an unknown one
  (tool -32601, resource -32002, prompt -32602; `resources/subscribe` and
  completion too). It only ever narrows: groups and the scope/role filter
  still apply.
- It is synchronous and runs on the hot path: no I/O. Resolve what it needs
  upstream (an HTTP layer, a loopback `.extension(..)`, `session_init`) and
  read it from the view.
- `McpMember`: `name()` (tool/prompt name, resource URI), `group()`, `meta()`,
  `requirements()`, `is_tool()`/`is_resource()`/`is_prompt()`, `as_tool()`.
  `McpView`: `session_id()`, `is_persistent()`, `is_group_enabled(name)`,
  `principal()`, `subject()`, `has_role`, `has_scope`, `identity::<T>()`,
  `extension::<T>()` (by reference), `header(name)`, `parts()`.
- A session-private member the filter hides does not shadow a registry
  namesake: the caller gets the registry one, if the filter admits it.
- **Listed vs. reachable**: override `listed(member, view) -> bool` (default
  `true`) to leave a member out of `tools/list` / `resources/list` /
  `resources/templates/list` / `prompts/list` while it still answers by name
  (call, read, subscribe, `prompts/get`, completion). It is asked on lists
  only, and only about members `visible` accepted — so a list can never show
  what a lookup would not find, and a filter that does not override it hides
  at list **and** lookup, as before. `listed` is curation (a short catalog,
  members reached by a name the client learns elsewhere), **not** access
  control: anyone who knows the name can call. An unlisted session-private
  member still shadows its registry namesake.
- **Whole-list decision** (a ranking such as "top N by usage", or state to
  resolve once per request instead of once per member): override
  `listed_all(&self, members: &[McpMember<'_>], view: &McpView<'_>) ->
  Vec<bool>` — called **once per list request**, one family per call, with
  every member the list would otherwise carry (after groups, `visible`,
  shadowing and `mcp.auth.filter-members`), in list order; return one `bool`
  per member (a shorter result leaves the rest out). The default calls
  `listed` per member; an override replaces it. Under `mcp.page-size` it
  always receives the whole list, once per page request — keep the answer
  stable between pages, a different one invalidates the cursor (-32602). Do
  not cache per-list state in the filter behind a lock to work around
  per-member `listed`: use `listed_all`.

  ```rust
  # #[derive(Clone)]
  # pub struct TopTools;
  impl McpViewFilter for TopTools {
      fn visible(&self, _member: McpMember<'_>, _view: &McpView<'_>) -> bool {
          true
      }

      fn listed_all(&self, members: &[McpMember<'_>], _view: &McpView<'_>) -> Vec<bool> {
          // Rank once over the whole list: here, the 20 first names.
          let mut ranked: Vec<usize> = (0..members.len()).collect();
          ranked.sort_by_key(|&i| members[i].name());
          let mut keep = vec![false; members.len()];
          for &i in ranked.iter().take(20) {
              keep[i] = true;
          }
          keep
      }
  }
  # fn main() {}
  ```
- Nothing is pushed when the filter's answer changes: call
  `McpSession::notify_list_changed()` (via `McpSessions`) for the sessions
  concerned. A missing filter bean is a boot panic.

### Extension methods — `#[method]` and `capabilities.extensions`

A JSON-RPC method MCP itself does not define — an official extension
(`skills/list`) or a vendor one (`acme/render`) — is a `#[method]` member of
a `#[routes]` MCP impl, next to its tools:

```rust
#[derive(serde::Deserialize)]
pub struct GetSkill { pub uri: String }

#[controller]
pub struct Skills;

#[routes]
impl Skills {
    #[method(name = "skills/list")]
    async fn list(&self) -> serde_json::Value {
        serde_json::json!({ "skills": [] })
    }

    #[method(name = "skills/get", scopes = "skills:read")]
    async fn get(&self, Params(p): Params<GetSkill>) -> Result<serde_json::Value, McpError> {
        Err(McpError::NotFound(p.uri))
    }

    /// A vendor method reading its raw call.
    #[method(name = "acme/echo")]
    async fn echo(&self, call: MethodCall) -> Json<serde_json::Value> {
        Json(call.params)
    }
}

# async fn __doc(b: AppBuilder) -> impl Sized {
b.plugin(
        McpServer::new()
            // advertised under `capabilities.extensions` by `initialize` and `server/discover`
            .with_extension("io.modelcontextprotocol/skills", serde_json::json!({})),
    )
    .build_state().await
    .register_mcp_service::<Skills>()
# }
# fn main() {}
```

- `#[method(name = "…")]` — `name` is required and is the wire method;
  `scopes` / `any_scopes` as on `#[tool]`. No `group`: a method is not a list
  entry. Guards, interceptors, `#[roles]` and `#[inject(identity)]` work as on
  a tool.
- Parameters: `&self` plus `Params<T>` (`T: Deserialize` — no schema is
  published, so no `JsonSchema`/`ObjectParams`), `MethodCall` (`method`,
  raw `params`, `parts`, `session`, `session_id()`, `extension::<T>()`,
  `identity::<T>()`), `CancelToken`, `McpSession`, `Progress`. Not
  `McpClient` (compile error).
- Returns: `serde_json::Value`, `Json<T>`, `()` (an empty object) or
  `Result<_, E: Into<McpError>>`. The value is the JSON-RPC `result`,
  verbatim; every `McpError` is a JSON-RPC error (no `isError` plane).
- Served over stateful HTTP, `mcp.stateless` and loopback alike. A method no
  member declares stays `-32601`.
- `McpServer::with_extension(id, settings)`: `settings` must be a JSON object
  (boot panic otherwise); the same id again replaces it. Two extensions gate
  their methods: `skills/*` needs `io.modelcontextprotocol/skills`
  (`resources/directory/read` needs its `{"directoryRead": true}`), `tasks/*`
  needs `io.modelcontextprotocol/tasks` — unadvertised, the endpoint answers
  `-32601` and a `#[method]` so named is a **boot panic**. So is a core MCP
  method name (`tools/list`, …) and a duplicate method name across services.
- Tests: `mcp.call_method::<Out>("skills/list", ()).await?` /
  `call_method_raw(method, params)` (`serde_json::Value`) on the `app.mcp()`
  client.

### Endpoint-wide dynamic members — `McpRegistry`

The plugin provides `McpRegistry`: members any bean adds after boot, served to
every session and every sessionless caller. The plugin-host shape (tool packs
loaded at runtime, MCP Apps `ui://` resources registered on demand):

```rust
#[derive(serde::Deserialize, schemars::JsonSchema, ObjectParams)]
pub struct EchoIn { pub text: String }

/// Loads a tool pack after boot — every session sees it.
#[derive(Clone)]
pub struct PackLoader { mcp: McpRegistry }

#[bean]
impl PackLoader {
    pub fn new(mcp: McpRegistry) -> Self { Self { mcp } }   // the registry is a plugin-provided bean

    pub fn load_echo(&self) -> Result<(), McpMemberError> {
        self.mcp.edit(|edit| {                                // atomic: all or nothing, ONE list_changed per touched family
            edit.upsert_tool(                                 // replaces a registry namesake; a catalog namesake is Err
                DynamicTool::new("echo")
                    .description("Echo the text back")
                    .meta(meta!({ "ui": { "resourceUri": "ui://widgets/echo" } }))
                    .handler(|p: EchoIn, _call: ToolCall| async move { p.text }),
            )?;
            edit.upsert_resource(
                DynamicResource::new("ui://widgets/echo", "echo widget")
                    .handler(|_call: ResourceCall| async { "<html></html>".to_string() }),
            )?;
            Ok(())
        })
    }

    pub fn unload_echo(&self) {
        self.mcp.remove_tool("echo");                         // `false` when absent — removals never fail
        self.mcp.remove_resource("ui://widgets/echo");
    }
}
# fn main() {}
```

- One-shot: `add_*` (Err on any namesake), `upsert_*` (replaces a registry
  member of the same key; `Ok(true)` when it did), `remove_*` (`bool`), for
  tools (by name), resources (by URI — a template by its URI text) and
  prompts (by name); reads `has_tool`/`has_resource`/`has_prompt`,
  `tool_names`, `is_empty`. `edit` runs the closure under the registry's write
  lock: keep it synchronous.
- Precedence **catalog > session-private > registry**: a catalog key can never
  be taken (the add is `Err`; a member added before the endpoint is mounted —
  from a `#[post_construct]`/`#[on_start]` — that clashes with the catalog is a
  **boot panic**); a session-private member shadows a registry namesake for
  that session only, with no cross-check at add time.
- Every change notifies every live session and sessionless
  `subscriptions/listen` stream, once per touched family, with no per-session
  rebuild: the handler merges the session view and the registry view at
  request time (O(registry members) per change; the no-registry hot path is
  unchanged).
- Works before the mount, under `mcp.stateless`, and with `mcp.enabled: false`
  (accepts members, serves nothing). The endpoint is mounted even when no
  MCP service is registered — a registry-only server is valid.

### MCP auth — OAuth 2.1 resource server (`mcp.auth.*`)

Works with ANY OIDC IdP (Keycloak, Auth0, Entra, Okta). Three YAML keys:

```yaml
server:
  public-url: https://api.example.com     # the app's external origin (framework-wide key)
mcp:
  auth:
    issuer: https://id.example.com/realms/acme
    public-client-id: mcp-public          # optional; enables the static DCR shim
```

Everything else is discovered from the issuer. You get: local JWT validation
(JWKS, zero network per request), audience = canonical resource URI
(`mcp.auth.resource`, default `{server.public-url}{mcp.path}`), 401 challenges
with `WWW-Authenticate: Bearer resource_metadata="…"` (RFC 9728), public
protected-resource metadata at `/.well-known/oauth-protected-resource{path}`,
and — when `public-client-id` is set — a DCR shim (`POST {path}/oauth/register`
hands every client that pre-created public client id and echoes the
advertised scopes as `scope`; redirect URIs must already be configured on the
IdP client). With the shim on, set `mcp.auth.scopes-supported` (or
`required-scopes`) — boot WARNs otherwise, since clients then invent a scope
the IdP refuses (`invalid_scope`). IdP outages → 503, not 401. No `mcp.auth`
section → unauthenticated server. Logs: every refused credential is one WARN
`MCP request rejected` with a `cause` (`token_expired`, `claims`,
`unknown_kid`, `algorithm_refused`, …; a request with no credentials is DEBUG),
every MCP request one DEBUG `MCP request` line (`rpc_method`, `status`,
`auth`, `azp`), every DCR call one line (`client_id`) — never the token.

**Several public clients** — one IdP client per client family (hosted agents
vs local CLIs on loopback) instead of `public-client-id`:

```yaml
mcp:
  auth:
    issuer: https://id.example.com/realms/acme
    public-clients:                      # exclusive with public-client-id
      - client-id: mcp-saas
        redirect-uri-allowlist:          # required per entry (no default list)
          - "https://claude.ai/api/mcp/auth_callback"
          - "https://dust.tt/*"
      - client-id: mcp-local-cli
        redirect-uri-allowlist: ["http://127.0.0.1:*", "http://localhost:*"]
        allowed-scopes: ["mcp", "mcp:read"]   # optional cap on effective scopes
    enforce-azp: true                    # optional, default false
```

The shim answers `POST {path}/oauth/register` with the FIRST entry whose
allowlist covers ALL requested `redirect_uris` (and that entry's scope:
`scopes`, else `scopes-supported` ∩ `allowed-scopes`); URIs split across
entries or covered by none, or a non-string entry → `400
invalid_redirect_uri` (no silent drop).
`enforce-azp: true` refuses (401, `cause=claims`) a bearer whose `azp`
(`client_id` only when `azp` is absent; a malformed `azp` is refused) is not
a declared client; `allowed-scopes` makes the effective scopes
`token ∩ allowlist` before `required-scopes`, `#[tool(scopes)]` and
`filter-members` — it caps scopes, NOT roles or raw claims (boot error when
`roles-claim` is the scope claim). Both apply on HTTP and loopback
bearers, not to Basic; boot error with `token-validation: userinfo`, or when
`public-client-id` / top-level `redirect-uri-allowlist` is set alongside
`public-clients`. `McpPrincipal::client_id()` returns the token's client.

Other `mcp.auth.*` keys (all optional): `resource`/`resource-name`, `discovery`
(`eager`|`lazy`|`off`) + `discovery-ttl-secs`/`jwks-url`/explicit
endpoints (absolute `https` URLs unless `allow-insecure`, checked at boot),
`token-validation` (`jwt` default — local JWKS, zero network per request;
`introspection` — RFC 7662 for opaque tokens, requires the confidential
`client-id` + `client-secret`; `userinfo` — OIDC userinfo probe for
Google-style opaque tokens, forces `audience: skip`) with
`introspection-endpoint`/`userinfo-endpoint` overrides and an opaque-token
cache (`opaque-cache-ttl-secs` 60 — capped by the token's `exp`, rejections
cached 5s, IdP outages never; `opaque-cache-max-entries` 1024),
`allowed-algorithms`, `clock-skew-secs`, `jwks-min-refresh-interval-secs`
(default 10: minimum delay between two JWKS re-reads; a token signed by a
just-rotated key gets 401 until it elapses — set 0 in key-rotation tests),
`audience`
(`resource`|`any-of`|`client-id`|`skip`) + `extra-audiences` (Auth0/Entra),
`required-scopes` (server-wide floor → 403), `scopes-supported` (both: one
RFC 6749 scope token per entry — `[openid, profile]`, never `["openid profile"]`;
empty entries, spaces, `"`, `\` fail at boot), `scope-claim`
(default `scope` then `scp`; Auth0 RBAC → `permissions`; a name or a dotted
path such as `app.authz.permissions`, resolved like `roles-claim`), `roles-claim`
(default `roles` + Keycloak `realm_access.roles`; a name or a dotted path such
as `realm_access.roles` — a claim literally named with the dots wins), `client-roles-for`
(Keycloak `resource_access.<id>.roles`), `shim`, `registration-path`,
`redirect-uri-allowlist` (single-client form), `public-clients`, `enforce-azp`, `extra-authorize-params` (map merged into every
authorization request — Auth0 `audience`, Google `access_type=offline`;
requires the shim: the mirrored metadata's `authorization_endpoint` is
rewritten to `{mcp.path}/oauth/authorize`, which 302-redirects to the IdP
with the params applied, server config winning over client duplicates),
`filter-members` (true — list operations hide members the
caller cannot invoke), `allow-insecure` (http issuer, dev), `allowed-origins`.

**HTTP Basic** (`mcp.auth.basic.*`): `username` (no `:`), `password`
(`${ENV}`), optional `realm` (default `mcp`), `roles`, `scopes`. Stands alone
(no `issuer` ⇒ no PRM/discovery/shim, challenge `WWW-Authenticate: Basic
realm="…"`) or composes with OAuth (the `Authorization` scheme picks the path;
a 401 carries both challenges). The principal is built once at boot
(`sub` = username); `#[roles]`, `#[tool(scopes)]` and `required-scopes` apply
as to a token; compares are constant-time. Neither `issuer` nor `basic` under
`mcp.auth` is a boot error.

Per-tool authorization:

```rust,ignore
#[tool(scopes = "mcp:read")]                       // caller must hold ALL listed scopes
#[tool(any_scopes = ["mcp:admin", "mcp:write"])]   // at least ONE
#[roles("admin")]                                  // same RolesGuard as HTTP routes
async fn secure(&self, #[inject(identity)] principal: McpPrincipal) -> String { … }
```

Scope denials are JSON-RPC errors with agent-actionable text ("re-authorize
requesting them").

**Identity.** `#[inject(identity)]` on a `#[tool]`/`#[resource]`/`#[prompt]`/
`#[completion]` parameter runs the type's `FromRequestPartsVia` extractor
against the app state — the HTTP contract (llm/security.md):

- `McpPrincipal` — what the `mcp.auth` layer validated: `principal.user`
  (`Arc<AuthenticatedUser>`, reads via `Deref`: `principal.user.sub`; owned
  copy `(*principal.user).clone()`), `principal.scopes`,
  `principal.token_hash`. Implements `Identity` + `RoleBasedIdentity`, so
  `#[roles]`/guards work. No principal on the request (no `mcp.auth`) → JSON-RPC
  `unauthorized`.
- `AuthenticatedUser` — its HTTP extractor: validates the bearer itself and
  needs the `Arc<JwtClaimsValidator>` bean (compile error at
  `.register_mcp_service::<Svc>()` without it). It does NOT read the
  `mcp.auth` principal: under `mcp.auth` use `McpPrincipal`.
- Any app `FromRequestParts` type works as on HTTP (app layers wrap `/mcp`, so
  their request extensions are visible).
- `Option<T>` — the type's optional extractor (`None` when the caller is
  absent).

Rejection → `McpError` by kind (401 → `Unauthorized`). Order per call: scope
check → identity → guards → params → method.

**REST routes judged like `/mcp` (`McpAuthorizer`).** The plugin provides the
`/mcp` request check as a bean. `authorize(&HeaderMap).await` runs exactly what
the endpoint runs (`mcp.allowed-origins`, bearer/Basic read, the
`McpTokenValidator` bean, `enforce-azp` + per-client `allowed-scopes`,
`required-scopes`) and returns `Ok(McpPrincipal)` or `Err(Response)` — the
`/mcp` refusal itself (401/403/503, the `WWW-Authenticate` challenges with
`resource_metadata`, the OAuth JSON body). Never copy the challenge-building
code. Without `mcp.auth` the bean is disabled and fails closed (503, no
challenge); `is_enabled()` tells.

```rust
use r2e::prelude::*;
use r2e::http::{HeaderMap, Response};

#[controller(path = "/api")]
pub struct Api {
    #[inject] auth: McpAuthorizer,
}

#[routes]
impl Api {
    #[get("/me")]
    async fn me(&self, headers: HeaderMap) -> Result<String, Response> {
        let principal = self.auth.authorize(&headers).await?;
        Ok(principal.user.sub.clone())
    }
}
# fn main() {}
```

**Struct-level identity (endpoint identity).** `#[inject(identity)]` /
`#[inject(request)]` *fields* on the service struct follow the `#[controller]`
contract (same attributes, same extractors, `#[request_helper]`, members read
`self.<field>`), but are extracted **once per HTTP request** in a layer on
`/mcp`, before rmcp parses the body: the whole endpoint fails closed —
`initialize` included, no session opened — with the extractor's **HTTP**
rejection (`Option<T>` admits anonymous callers with `None`). Every registered
service's scope runs on every request; `OPTIONS` is skipped. Members run on the
request façade (name associated items via the service type, never expose
`Self` in a member signature). `#[roles]` checks the struct identity
(`RoleBasedIdentity`); lists are filtered for it; a session is bound to its
subject (`Identity`). Under `mcp.auth` the field may be `McpPrincipal` (the
deposited principal, validated once); an app identity's bare 401 gets the
`mcp.auth` challenge appended. Request-scoped field types must be `Clone`
(checked at `.register_mcp_service::<Svc>()`).

```rust
use r2e::prelude::*;
use r2e::http::HeaderMap;

#[controller]
pub struct AccountTools {
    #[inject(identity)] principal: McpPrincipal,
    #[inject(request)] headers: HeaderMap,
}

#[routes]
impl AccountTools {
    #[tool]
    async fn whoami(&self) -> String { self.greet("hello") }

    #[tool]
    #[roles("admin")]
    async fn audit(&self) -> String { format!("audit by {}", self.principal.user.sub) }

    #[request_helper]
    fn greet(&self, word: &str) -> String {
        format!("{word} {} via {:?}", self.principal.user.sub, self.headers.get("x-request-id"))
    }
}
# fn main() {}
```

```rust
use r2e::prelude::*;

#[controller]
pub struct AccountTools;

#[routes]
impl AccountTools {
    /// Who is calling?
    #[tool]
    async fn whoami(&self, #[inject(identity)] principal: McpPrincipal) -> String {
        format!("{} ({} scopes)", principal.user.sub, principal.scopes.len())
    }

    /// Admins only — the shared RolesGuard over the principal's roles.
    #[tool]
    #[roles("admin")]
    async fn audit(&self, #[inject(identity)] principal: McpPrincipal) -> String {
        format!("audit by {}", principal.user.sub)
    }
}
# fn main() {}
```

A member taking the raw call can still look the caller up from the request
extensions (this is NOT what `#[inject(identity)]` uses):

```rust
# use r2e::prelude::*;
# use std::sync::Arc;
# fn __doc(call: ToolCall) {
call.extension::<McpPrincipal>();           // the mcp.auth principal, if any
call.identity::<AuthenticatedUser>();       // Arc<T> extension first -> (*arc).clone()
                                            // plain T extension second -> .clone()
                                            // neither, or no HTTP parts -> None
call.identity::<Arc<AuthenticatedUser>>();  // the shared handle: no copy
# }
# fn main() {}
```

`ToolRoute::description` is `Option<Cow<'static, str>>` (rmcp's `Tool` stores a
`Cow`, and `tools/list` clones the prebuilt list per request, so `#[tool]`
emits `Cow::Borrowed` and the clone copies a pointer pair). Hand-built routes:
`Some(s.into())` for a `String`, `Some("…".into())` for a literal.

Testing (feature `mcp-testing` on the `r2e` facade): boot with zero network I/O —

```rust
use r2e::r2e_mcp::testing::pin_mcp_validator;
# fn __doc() {
let jwt = TestJwt::for_resource("http://localhost:3000/mcp");   // aud = resource
let b = pin_mcp_validator(AppBuilder::new(), &jwt, "http://localhost:3000/mcp"); // BEFORE load_config
let token = jwt.token_builder("alice").scopes(&["mcp:write"]).build();
// TokenBuilder also: .audiences(&[...]) (array aud), .realm_roles/.client_roles (Keycloak),
// .claim("scp", ...) (Entra/Okta), .expired()
# }
```

The same feature gives `TestApp` an MCP client — a real session on the mounted
endpoint, in process. Use it instead of POSTing JSON-RPC envelopes:

```rust
use r2e::r2e_mcp::testing::{McpNotification, McpTestError, McpTestExt};
# async fn __doc(app: r2e_test::TestApp) -> Result<(), McpTestError> {
let mcp = app.mcp().await;                                   // anonymous session
let out: serde_json::Value =
    mcp.call_tool("add", serde_json::json!({ "a": 2.0, "b": 3.0 })).await?;
let names: Vec<String> = mcp.tool_names().await;

// Same identity as `app.get(..).as_user(..)`: a TestJwt bearer through the
// real validator, bound to the endpoint's resource (no `for_resource` needed).
let alice = app.mcp().as_user("alice", &["admin"]).with_scopes(&["mcp:write"]).await;
let refused = app.mcp().bearer("not-a-token").try_connect().await;   // Result, no panic

// Failures are values.
match alice.call_tool_text("nope", ()).await {
    Err(McpTestError::Rpc { code, .. }) => assert_eq!(code, -32601),  // unknown tool
    other => panic!("{other:?}"),
}

// Server notifications are recorded (arrival order is not send order).
alice.wait_for(|n| *n == McpNotification::ToolListChanged).await;    // 5 s, panics
let seen: Vec<McpNotification> = alice.notifications();
# Ok(()) }
```

- `call_tool::<Out>` decodes `structuredContent`, else the first text block;
  `call_tool_text` joins text blocks; `call_tool_raw` returns the
  `CallToolResult`. Also `list_tools`, `list_resources`,
  `list_resource_templates`, `read_resource(_text)`, `read_resource_raw`
  (the whole result: `ttl_ms`, `cache_scope`, `meta`), `list_prompts`,
  `get_prompt(name, args)`. Arguments: any `Serialize` JSON object, or `()`.
- `McpTestError`: `Rpc { code, message, data }` (`-32601` unknown tool,
  `-32602` invalid params, `-32600` + `data: "forbidden"` for a guard / role /
  scope refusal), `Tool(result)` (`isError: true`), `Decode`, `Transport`.
- `.as_principal(p)` skips token validation; `.session_id("…")` names the
  session; `mcp.session()` is the underlying `LoopbackSession`;
  `wait_for_within(timeout, pred)` returns `None` on timeout.
- Keep raw HTTP only for the HTTP envelope itself: the 401 +
  `WWW-Authenticate` challenge, well-known routes, host/origin checks, guards
  reading transport headers.

See `examples/example-mcp/tests/mcp_e2e.rs`; exhaustive protocol and auth
cases live in `r2e-mcp/tests`.

### Do not

- Do not take beans or config as member parameters — they are `#[inject]` /
  `#[config]` fields on the `#[controller]` struct.
- Do not expect an in-result error plane on resources and prompts:
  `McpError::tool(...)` degrades there to JSON-RPC -32603.
- Do not give a prompt non-string argument fields — MCP argument values are
  strings.
- Do not try to hide a tool by filtering `tools/list` yourself (a layer, a
  wrapper) — use a group, or `McpServer::view_filter` for a per-request rule:
  both make the member uncallable too, a hand-filtered list would not.
- Do not do I/O in `McpViewFilter::visible` — it runs per member on every
  list and lookup; read a value resolved upstream.
- Do not hand-route an extension method with an axum layer or a raw handler —
  declare a `#[method]` member; do not name one after a core MCP method.
- Do not put HTTP routes and MCP members in the same `#[routes]` impl — it
  is a compile error; write one adapter type per port over a shared bean.
- Do not write `#[mcp_routes]` — it was removed in 0.11; the macro is `#[routes]`.
- Do not drive your own tools over HTTP from inside the process — open a
  loopback session (`McpLoopback`, feature `mcp-loopback`); do not add a
  transport-neutral "call context" either: identity is resolved at connect
  into the same request parts the HTTP path uses.
