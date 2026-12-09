# MCP Server (Model Context Protocol)

**Crate:** `r2e-mcp` · **Feature flag:** `mcp` (in `full`)

Expose tools to MCP clients (Claude, `npx @modelcontextprotocol/inspector`,
any agent) over MCP's **streamable-HTTP** transport, with the full R2E
runtime behind them: `#[inject]` beans, `#[config]`, guards, interceptors,
typed config, graceful shutdown, sharded serving, `TestApp`.

rmcp is used for the wire protocol only — **R2E dispatches tools itself**.
User code never imports rmcp directly; the raw wire escape hatches
(`CallToolResult`, `GetPromptResult`, `PromptMessage`, `PromptMessageRole`,
`ResourceContents`) are deliberately re-exported by `r2e-mcp` for hand-built
results.

## TL;DR

Expose MCP tools to agents (Claude, MCP Inspector) with the full R2E runtime behind them. `#[controller]` + `#[routes]` turn plain async methods into tools (one type exposes one port: HTTP routes and MCP members live on separate types over the same beans; `#[mcp_routes]` from 0.10 and earlier is simply renamed `#[routes]`): `#[tool(read_only)] async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut>` — the `schemars` schema of `AddIn` becomes the `inputSchema` (doc comments → descriptions), `Json<T>` returns are dual-encoded (`structuredContent` + text) and advertise an `outputSchema`. Guards and interceptors are the SAME machinery as HTTP (`#[guard(...)]` reads real transport headers; `#[intercept(...)]` specs are prebuilt from the bean graph), and a missing bean is a compile error at `.register_mcp_service::<T>()`. Setup is one line: `.plugin(McpServer::new())` mounts the streamable-HTTP endpoint at `/mcp` (config `mcp.*`), shares one session map across SO_REUSEPORT workers, and terminates live SSE streams on graceful shutdown. rmcp is the wire only — raw wire escape hatches are re-exported by R2E, so user code never imports rmcp directly. Requires feature `mcp`. Domain failures return `McpError::tool(...)` → `isError: true` results the agent can read; set `mcp.allowed-hosts` behind a proxy (loopback-only `Host` allowlist by default). Auth: two YAML keys (`mcp.auth.issuer` + `server.public-url`) make the endpoint an OAuth 2.1 resource server for any OIDC IdP — JWKS-backed JWT validation, RFC 9728 protected-resource metadata + `WWW-Authenticate` challenges, and (with `public-client-id`) a static DCR shim for IdPs without dynamic client registration (Keycloak, Google, Entra, Okta); per-tool `#[tool(scopes = ...)]` + shared `#[roles]` guards, `tools/list` filtered to what the caller can invoke, and a no-Docker test fast path (`TestJwt::for_resource` + `pin_mcp_validator`, feature `mcp-testing`).

## Quick start

```rust
use r2e::prelude::*;
use schemars::JsonSchema;

#[derive(serde::Deserialize, JsonSchema, ObjectParams)]
pub struct AddIn {
    /// Left operand.
    pub a: f64,
    /// Right operand.
    pub b: f64,
}

#[derive(serde::Serialize, JsonSchema)]
pub struct AddOut {
    pub value: f64,
}

#[controller]                       // same attribute as HTTP controllers
pub struct MathTools {
    #[inject] calc: CalcService,    // beans + #[config] fields work as usual
}

#[routes]
impl MathTools {
    /// Add two numbers.            // doc comment → tool description
    #[tool(read_only, idempotent)]
    async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut> {
        Json(AddOut { value: self.calc.add(p.a, p.b) })
    }
}
```

```rust
AppBuilder::new()
    .plugin(McpServer::new())               // mounts the endpoint at /mcp
    .provide(CalcService::default())
    .build_state().await
    .register_mcp_service::<MathTools>()    // compile-time bean check, like register_controller
    .serve_auto().await
```

Point the MCP Inspector at `http://localhost:3000/mcp`. A missing bean or a
bad `#[config]` key is caught at `register_mcp_service` — a missing
`.plugin(McpServer::new())` is a startup panic naming the fix.

## Tool signatures

`&self` plus **at most one of each**:

| parameter | meaning |
|---|---|
| `Params<T>` | Typed tool arguments. `T: Deserialize + JsonSchema + ObjectParams`; derive all three on a named-field struct. The sealed marker rejects scalar/tuple/enum root schemas at compile time. The schema becomes the tool's `inputSchema` (doc comments → property descriptions, `Option<..>` fields → not required, nested types/enums kept as inline `$defs`). |
| `ToolCall` | Everything about the call: `arguments` (raw JSON), `parts` (HTTP request parts of the transport request — headers, URI, extensions), `request_id`, `cancel` (`CancelToken`, fired on client abort / shutdown). |
| `CancelToken` | Just the cancellation token. |
| `McpSession` | The caller's session handle: change what this session sees (see Dynamic members). At most one. |
| `Progress` | Reports `notifications/progress` for this call (see Progress). Also on `ToolCall::progress`. |
| `McpClient<'_>` | Asks the user for input mid-call (see Elicitation). Also `ToolCall::client()`. |
| `#[inject(identity)] user: I` / `Option<I>` | The caller, extracted exactly like an HTTP route's identity (`McpPrincipal` under `mcp.auth`, or any app identity type — see Identity in the Auth section). |

Anything else is a targeted compile error — beans and config go on the
struct, not on methods.

Return types (`IntoToolResult`):

| return | wire result |
|---|---|
| `String` / `&str` | one text content block |
| `()` | empty success |
| `Json<T: Serialize + JsonSchema>` | dual-encoded: `structuredContent` + a JSON text block; the tool advertises an `outputSchema` |
| `CallToolResult` | passed through as-is |
| `Result<_, E: Into<McpError>>` | see error mapping below |
| `Result<_, E>` with `E` a `#[derive(ApiError)]` type (any `IntoHttpResponse` error) | projected by its HTTP status, see [Domain errors shared with HTTP](#domain-errors-shared-with-http) |

## `#[tool]` metadata

```rust
#[tool(name = "divide", title = "Division", read_only, destructive, idempotent, open_world)]
```

- `name` — wire name override (default: the method name). Tool names are
  **global across all registered services**; a duplicate is a boot panic
  naming both services.
- Doc comment → `description`, verbatim (paragraph breaks preserved).
- `read_only` / `destructive` / `idempotent` / `open_world` — advisory MCP
  annotations (clients use them for confirmation UX, never for security).
- `meta = <expr>` — a free-form `_meta` object passed through verbatim in
  `tools/list` (MCP Apps use `_meta.ui.resourceUri` to bind a tool to its
  `ui://` widget). Any `Into<MetaObject>` expression works; the `meta!` macro
  takes a JSON object literal. `#[resource]` and `#[prompt]` accept the same
  attribute, and dynamic members have a `.meta(..)` builder step.

```rust
#[tool(meta = meta!({ "ui": { "resourceUri": "ui://widgets/chart" } }))]
async fn chart(&self) -> &'static str { "rendered" }
```

## Error mapping

`McpError::tool("division by zero")` produces a **successful** JSON-RPC
response with `result.isError = true` — the agent reads the message and can
retry with better arguments. Everything else maps to JSON-RPC errors:

| condition | JSON-RPC |
|---|---|
| arguments don't match `inputSchema` (validated before dispatch) | `-32602 invalid_params` |
| unknown tool name | `-32601 method_not_found` |
| guard rejection | `-32600` with the HTTP status text (`data: "forbidden"`, message carries the rejection body) |
| `McpError::Internal` / panics | `-32603 internal_error` |
| `McpError::Rpc(ErrorData)` / `McpError::rpc(code, message, data)` | that code, message and `data`, unchanged |

### Domain errors shared with HTTP

A member declared `-> Result<X, E>` (spelled `Result` with two arguments) may
use as `E` any `IntoHttpResponse` type — typically the `#[derive(ApiError)]`
enum the HTTP routes already return — with no `From` into `McpError`:

```rust
#[tool]
async fn find(&self, Params(p): Params<Sku>) -> Result<String, ShopError> {
    self.shop.find(&p.sku)
}
```

An `E` that is `Into<McpError>` (`McpError`, `HttpError`, `Rejection`, your
own `From`) keeps that conversion. Otherwise the error is rendered as HTTP
renders it, read back with `Rejection::from_rendered` (message = the body's
`"error"` string — never a `#[from]` source) and mapped by
`From<Rejection>`:

| HTTP status (kind) | `#[tool]` | `#[resource]` / `#[prompt]` / `#[method]` |
|---|---|---|
| 401 / 403 | `-32600`, `data: "unauthorized"` / `"forbidden"` | same |
| 404 | `-32002` | same |
| 409, 429, 405 | result with `isError: true` | `-32603` |
| 400, 413, 415, 422, other 4xx | `-32602` | same |
| 5xx | `-32603` | same |

By hand (a dynamic member, a method returning `McpError`):
`.map_err(r2e_mcp::http_error_to_mcp)?`.

### A JSON-RPC error of your own

The named variants each own one standard code. When none fits — an
application code in your own range, a structured `data` payload the client
decodes, an error received from another JSON-RPC peer and relayed — return
the error itself:

```rust
#[tool]
async fn export(&self) -> Result<String, McpError> {
    Err(McpError::rpc(
        -32050,
        "quota exceeded",
        Some(json!({ "retry_after_secs": 30 })),
    ))
}
```

`McpError::Rpc` holds an `ErrorData` (rmcp's type, re-exported as
`r2e_mcp::ErrorData`) and `From<ErrorData>` makes `?` work on one. It is sent
as written — no code remapping, no `data` rewriting — from tools (as a
JSON-RPC error, not an `isError` result), resources, prompts, extension
methods and completion providers, for catalog and dynamic members, over
HTTP, stateless serving and the loopback. Prefer a named variant whenever
one fits: clients key on the standard codes.

## Resources and prompts

The same impl block can expose the two other MCP member families —
`#[resource]` (fixed or templated readable data) and `#[prompt]` (reusable message
templates). One method = one member; a method carries exactly one of the
three markers. All members of a service share ONE core (built once from the
bean graph) and the same prebuilt guard/interceptor sets.

```rust
#[routes]
impl MathTools {
    /// The call log, one entry per line.
    #[resource(uri = "r2e://calc/call-log", mime_type = "text/plain")]
    async fn call_log(&self) -> String { self.log.entries().join("\n") }

    #[resource(uri = "r2e://users/{id}", mime_type = "application/json")]
    async fn user(&self, call: ResourceCall) -> Json<User> {
        Json(self.users.get(&call.variables["id"]).await?)
    }

    /// Walk the agent through a division.
    #[prompt(name = "explain_division")]
    async fn explain(&self, Params(p): Params<BinaryOperands>) -> String {
        format!("Divide {} by {} using the `divide` tool.", p.a, p.b)
    }
}
```

- `#[resource(uri = "…")]` — the URI is **required**. A value containing an
  RFC 6570 expression such as `{id}` is advertised through
  `resources/templates/list`; other values remain in `resources/list`.
  Templates and fixed URIs are global across services (a duplicate is a boot
  panic naming both). Optional keys: `name` (defaults to
  the method name), `title`, `description`, `mime_type` (advertised in
  `resources/list` and applied to text-shaped returns), `scopes`/`any_scopes`.
  Resource methods take **no `Params<T>`** (`resources/read` carries no
  arguments); `ResourceCall` replaces `ToolCall` (it adds the requested
  `uri` plus the captured template `variables`). Return types
  (`IntoResourceResult`): `String`/`&str` (text contents
  with the declared MIME type), `Json<T>` (`application/json` unless
  overridden), `ResourceContents` / `Vec<ResourceContents>`, and `Result<_,
  E: Into<McpError>>`. The cache fields of the `resources/read` result —
  `ttlMs`, `cacheScope` — have three levels: fixed values go on the attribute
  (`ttl = "30s"` — a duration string, or whole seconds as `ttl = 30` — and
  `cache_scope = "public" | "private"`; `DynamicResource::ttl(..)` /
  `.cache_scope(..)` on a dynamic resource); values computed per read wrap
  any of the returns above in `ResourceRead`
  (`ResourceRead::new(body).ttl(Duration::from_secs(30)).cache_scope(CacheScope::Private)`;
  the wrapped value keeps its URI and MIME handling, and what it sets
  overrides the attribute field by field); the whole `ReadResourceResult` is
  the escape hatch, sent as written. `DynamicResource::handler` accepts the
  same types.
- **Result `_meta`** — a `#[tool]`, `#[resource]` or `#[prompt]` wraps its
  return in `WithMeta::new(value, meta!({ .. }))` to set `_meta` on the
  `tools/call`, `resources/read` or `prompts/get` result; the wrapped value
  keeps its own conversion, and keys it already set are kept unless named
  again.
- `#[prompt]` — optional `name` (unique across services), `title`,
  `description`, `scopes`/`any_scopes`. A `Params<T>` parameter drives BOTH
  deserialization and the advertised `arguments` list (one entry per schema
  property: requiredness from `required`, descriptions from field doc
  comments — per the MCP spec argument *values* arrive as strings, so prefer
  string-typed fields for maximum client compatibility). `PromptCall`
  replaces `ToolCall`. Return types (`IntoPromptResult`): `String`/`&str`
  (one `user` message), `PromptMessage` / `Vec<PromptMessage>`,
  `GetPromptResult`, and `Result<_, E: Into<McpError>>`; the doc-comment
  description is attached to the result unless it already carries one.

`tools`, `resources` and `prompts` capabilities are always advertised with
`listChanged: true` (and `completions`), whether or not the catalog holds a
member of that family: the `McpRegistry` bean can add one at any time.
**Error mapping differs from tools**: resources
and prompts have no in-result error plane, so `McpError::Tool` degrades to a
JSON-RPC `-32603` internal error (message preserved, structured data
attached); everything else maps as in the table above. An unknown resource
URI is `-32002` (`RESOURCE_NOT_FOUND`); an unknown prompt name is `-32602`
(`invalid_params`, per the MCP spec).

Resource subscriptions are enabled whenever resources exist. Inject the
plugin-provided `McpResourceUpdates` bean and call `updates.notify(uri)` after
changing a resource. R2E sends `notifications/resources/updated` only to
sessions subscribed to that exact URI. Both legacy `resources/subscribe` /
`resources/unsubscribe` and the current `subscriptions/listen` filter are
handled; lagging sessions skip stale update hints (clients re-read the
resource for the actual contents). Modern `subscriptions/listen` acknowledges
URI interests before running the asynchronous session-init hook. Each update
is then filtered against the initialized view and the caller's scope/role
requirements; unknown or unauthorized URI interests receive no updates.
Legacy `resources/subscribe` refuses an unauthorized URI with the same
`-32002` "unknown resource" error as an unknown one, and stops relaying a
URI once it leaves the session's view or resolves to a replacement route.
A replacement requires a new `resources/subscribe`, with a fresh access check.

Auth is uniform across families: `scopes`/`any_scopes` on the marker,
`#[roles]`/`#[all_roles]`/`#[guard]` via the shared guard machinery, and
`resources/list` / `prompts/list` filtered to what the caller may access
(same `mcp.auth.filter-members` switch); denials are JSON-RPC `-32600` errors
with `data: "forbidden"` instead of `isError` results.

## Progress

A long member takes a `Progress` parameter (tools, resources and prompts
alike — also `ToolCall::progress` / `ResourceCall::progress` /
`PromptCall::progress`) and reports how far it has got:

```rust
#[tool]
async fn reindex(&self, progress: Progress) -> Result<String, McpError> {
    let items = self.repo.all().await?;
    for (i, item) in items.iter().enumerate() {
        self.index(item).await?;
        progress.report(i as f64 + 1.0, Some(items.len() as f64), None).await;
    }
    Ok("done".into())
}
```

- Only a request carrying `_meta.progressToken` gets notifications; without
  one every `report` is a no-op (`progress.is_requested()` tells which).
- `progress` must strictly increase (spec): a report that does not is
  dropped with a `debug!` log instead of sending invalid wire.
- Progress is advisory: `report` never fails; delivery errors are logged at
  `debug`.
- Notifications ride the request's own SSE stream, before the result. Under
  `mcp.json-response: true` the reply switches to SSE as soon as a report is
  sent (no report is lost); a call that sends none stays plain JSON.
- Once the member returns the stream closes: reports sent later (e.g. from a
  task the member spawned) are dropped.

## Elicitation

A member takes an `McpClient<'_>` parameter (tools, resources and prompts
alike — also `ToolCall::client()` / `ResourceCall::client()` /
`PromptCall::client()`) to ask the user for input while it runs
(`elicitation/create`):

```rust
#[derive(serde::Deserialize, JsonSchema)]
struct Confirm {
    /// Really delete it?
    confirmed: bool,
}

#[tool]
async fn delete_repo(&self, args: Params<Repo>, client: McpClient<'_>) -> Result<String, McpError> {
    match client.elicit::<Confirm>("confirm", format!("Delete {}?", args.0.name)).await? {
        Elicited::Accept(Confirm { confirmed: true }) => { /* … */ Ok("deleted".into()) }
        _ => Ok("kept".into()),
    }
}
```

- **Form mode** — `elicit::<T>(key, message)`: `T`'s JSON schema is the form.
  `key` names the question within the call — one constant per `elicit` site,
  `format!("item-{id}")` in a loop (see *Sessionless clients* below). The
  spec only allows a flat object of primitive properties (string, number,
  integer, boolean, enum); any other `T` fails with
  `ElicitError::InvalidSchema` before anything is sent.
- **URL mode** — `elicit_url(message, url, elicitation_id)`: sends the user
  to an out-of-band page (OAuth consent, payment). `Accept` only means the
  user agreed to open it, so confirm the outcome server-side.
- The answer is `Elicited::{Accept(T), Decline, Cancel}`. Failures are
  `ElicitError`: `Unsupported` (the client did not advertise that mode, so
  check `supports_elicitation()` / `supports_url_elicitation()` first),
  `NoChannel`, `Timeout`, `Cancelled` (the call was cancelled while
  waiting), `InvalidResponse` (the answer does not match `T`), `InvalidSchema`,
  `Transport`, `InputRequired` (sessionless clients: the question was sent
  back with the result — propagate it). `?` turns them into a tool error result the agent reads.
  `InvalidSchema` and `Transport` are server bugs and become internal errors.
- A member waits at most `mcp.elicitation-timeout-secs` (default 300) or
  `McpServer::with_elicitation_timeout`.
- The `'_` lifetime ties the client to the call: a request can only be
  delivered while the call is in flight, so moving an `McpClient` into a
  spawned task is a compile error.
- **Live elicitation needs an MCP session.** The client's answer arrives
  on a separate POST that rmcp routes by `Mcp-Session-Id`. Under
  `mcp.stateless: true` there is none, so every elicitation fails fast with
  `NoChannel` instead of hanging until the timeout.

### Sessionless clients (2026-07-28): multi-round-trip requests

A 2026-07-28 client negotiates per request and has no stream a server can
send a request on. It is served by **multi-round-trip requests** (MRTR,
SEP-2322) instead, once the endpoint has a key to sign its state with:

```yaml
mcp:
  request-state-key: ${MCP_REQUEST_STATE_KEY}   # at least 32 bytes
  mrtr-max-rounds: 10                           # default
```

The member's code is the same; what changes is how it runs:

1. `elicit("confirm", …)` finds no answer, records the question and returns
   `Err(ElicitError::InputRequired)`. The member returns (`?`), and the call
   is answered with `resultType: "input_required"`: the questions
   (`inputRequests`, by key) and an opaque `requestState`.
2. The client asks the user and **retries the same request** with
   `inputResponses` (by key) and the echoed `requestState`.
3. The member **runs again from the top**. `elicit("confirm", …)` now returns
   the answer.

What follows from that:

- **Ask first, act after.** Everything before the last `elicit` runs once per
  round. Put side effects after the questions, or make them idempotent.
- **A key identifies one question within a call.** Two `elicit` sites sharing
  a key share an answer. `elicit_url` uses its `elicitation_id` as the key.
- Several questions fit in one round: call `elicit` for each before
  propagating the first `InputRequired`. Otherwise each `?` is its own round.
- A pending question wins over whatever the member returned: swallowing
  `InputRequired` still yields `input_required`.
- Nothing is stored server-side, so any replica sharing the key serves any
  round. The state carries the answers of earlier rounds; it is **signed, not
  encrypted** (the client can read answers it gave), expires after
  `mcp.elicitation-timeout-secs`, and is bound to the caller (token subject),
  the method, the member and its arguments: a confirmation obtained for
  `delete(id = 1)` is rejected on `delete(id = 2)`. A rejected state is a
  `-32602` asking the client to retry without it; exceeding
  `mcp.mrtr-max-rounds` is a `-32600`.
- Only the answers to the questions of the previous round are read;
  `inputResponses` nobody asked for are ignored.
- Capabilities come from the request (`_meta` client capabilities), so
  `supports_elicitation()` works the same.
- **Without `mcp.request-state-key`** (or `McpServer::with_request_state_key`)
  MRTR is off: `elicit` fails with `NoChannel` for these clients. A key
  shorter than 32 bytes fails the boot.
- Session-based clients (2025-11-25 and older) keep the live path whether or
  not a key is set. The mode follows the protocol revision of the request;
  there is nothing to choose.

## Completion

Clients call `completion/complete` to autocomplete a prompt argument or a
resource-template variable while the user types. A `#[completion]` method
provides the suggestions; `complete(arg = "method")` on the prompt or
resource wires it to an argument or variable:

```rust
#[prompt(complete(lang = "languages"))]
async fn review(&self, Params(args): Params<ReviewArgs>) -> String {
    format!("Review this {} code.", args.lang)
}

#[resource(uri = "files://{dir}/{name}", complete(dir = "dirs", name = "file_names"))]
async fn file(&self, call: ResourceCall) -> Result<String, McpError> { /* … */ }

#[completion]
async fn languages(&self, c: Completion) -> Vec<String> {
    self.langs.iter().filter(|l| l.starts_with(&c.value)).cloned().collect()
}

#[completion]
async fn file_names(&self, c: Completion) -> Completions {
    // Values already chosen for the other variables arrive in `context`.
    match c.context.get("dir") {
        Some(dir) => Completions::new(self.repo.files_in(dir)),
        None => Completions::empty(),
    }
}
```

- A provider takes `&self` plus `Completion` (the reference, the argument
  name, the typed `value`, the `context` map, parts, request id, session),
  `CancelToken` or `#[inject(identity)]`. `Progress`, `McpClient` and
  `McpSession` are compile errors: completion is a per-keystroke lookup.
- It returns `Vec<String>`, `Completions` (to set `total` / `has_more`) or a
  `Result` of either. An `Err` becomes a JSON-RPC error.
- The wire list is capped at 100 values (the spec maximum). A longer list is
  truncated, with `hasMore: true` and `total` set to the full count unless
  the provider set its own.
- Checked at compile time: every `complete(...)` entry names a `#[completion]`
  method of the impl and an argument (prompts need `Params<T>`) or a variable
  of the URI template; fixed-URI resources cannot use `complete`; a
  `#[completion]` method nothing references is an error. Prompt argument
  names are checked at boot.
- A template reference is matched by its exact text first, then by shape:
  `files://{a}/{b}` finds `files://{dir}/{name}`.
- **Security.** The referenced member's scopes, roles and group visibility
  apply: a caller who cannot see the prompt or template gets the same
  `unknown completion reference` error as for a missing one. Custom guards
  and interceptors on the prompt or resource do **not** run; the completion
  method runs its own. Put guards (and any rate limiting — clients send one
  request per keystroke) on the `#[completion]` method.
- An argument with no provider gets an empty list. The `completions`
  capability is always advertised (a provider may arrive with any dynamic
  member).
- Dynamic members: `DynamicPrompt::with_completion(argument, handler)` and
  `DynamicResource::with_completion(variable, handler)`. A session refuses a
  provider naming no argument or variable with
  `McpMemberError::InvalidCompletion`.

## Extension methods and capabilities

MCP extensions (`io.modelcontextprotocol/skills`, MCP Apps, a vendor's own)
add JSON-RPC methods MCP itself does not define, and announce themselves under
`capabilities.extensions`. Both halves are declarative:

```rust
#[derive(Deserialize)]
pub struct GetSkill { pub uri: String }

#[controller]
pub struct Skills {
    #[inject] catalog: SkillCatalog,
}

#[routes]
impl Skills {
    #[method(name = "skills/list")]
    async fn list(&self) -> Json<SkillList> {
        Json(self.catalog.list())
    }

    #[method(name = "skills/get", scopes = "skills:read")]
    async fn get(&self, Params(p): Params<GetSkill>) -> Result<Json<Skill>, McpError> {
        self.catalog.get(&p.uri).map(Json).ok_or(McpError::NotFound(p.uri))
    }
}

AppBuilder::new()
    .plugin(McpServer::new().with_extension("io.modelcontextprotocol/skills", json!({})))
    .build_state().await
    .register_mcp_service::<Skills>()
```

- A `#[method(name = "…")]` member lives in the same `#[routes]` impl as
  tools, resources and prompts, and is served like a tool: same guards,
  interceptors, `#[roles]`, `scopes` / `any_scopes`, `#[inject(identity)]`,
  same `McpError` → JSON-RPC error table. It is not a list entry, so it has no
  `group` and no schema.
- Parameters: `Params<T>` (`T: Deserialize`), `MethodCall` (the raw call:
  `method`, `params`, `parts`, `session`, `session_id()`, `extension::<T>()`,
  `identity::<T>()`), `CancelToken`, `McpSession`, `Progress`. `McpClient` is a
  compile error: an extension method answers its request directly.
- Return `serde_json::Value`, `Json<T>`, `()` (an empty object) or
  `Result<_, E: Into<McpError>>`; the value is the JSON-RPC `result`,
  verbatim. There is no in-result error plane.
- It works over stateful HTTP, `mcp.stateless` and the loopback transport. A
  method nobody declares still answers `-32601`.
- `McpServer::with_extension(id, settings)` advertises the extension in
  `initialize` and `server/discover`. `settings` is the extension's settings
  object (`json!({})` when it has none; anything but an object aborts
  startup); declaring an id twice keeps the last settings.
- Two official extensions gate their methods, so a server cannot serve them
  unannounced: `skills/list` / `skills/get` need
  `io.modelcontextprotocol/skills` (`resources/directory/read` needs its
  `{"directoryRead": true}` setting), `tasks/get` / `tasks/update` /
  `tasks/cancel` need `io.modelcontextprotocol/tasks`. Without the extension
  the endpoint answers `-32601`, and a `#[method]` with such a name aborts
  startup with the `with_extension` call to add. A core MCP method name
  (`tools/list`, …) and a method name declared twice abort startup too.
- In tests: `mcp.call_method::<Out>("skills/list", ()).await?`, or
  `call_method_raw` for the untyped `Value`.

## Not implemented (deliberately)

SEP-2577 deprecates server-initiated sampling (`sampling/createMessage`),
roots (`roots/list`) and logging (`logging/setLevel` /
`notifications/message`); R2E implements none of them and advertises no
matching capability. Server logs go to `tracing` / OpenTelemetry — clients
see results and progress messages, not server logs.

## Guards and interceptors

All members (tools, resources, prompts) use the **same** `Guard<I>` /
`Interceptor<R>` machinery as HTTP routes
— any `#[derive(DecoratorBean)]` guard or interceptor works unchanged, built
once at registration from the bean graph:

```rust
#[routes]
#[intercept(Logged::info())]          // impl-level: wraps every tool (outermost)
impl MathTools {
    #[tool(destructive)]
    #[guard(ApiKeyGuard)]             // reads real transport request headers
    #[intercept(Audit::spec("mcp"))]  // method-level (inner)
    async fn clear(&self) -> String { ... }
}
```

Guards receive a `GuardContext` with the HTTP headers/URI of the transport
request carrying the tool call. A guard's `#[inject]` dependencies are folded
into the service's `EndpointDeps` — a missing bean is a compile error at
`register_mcp_service`.

Impl-level decorators are built once per MCP service and shared by all of its
members. In particular, a stateful impl-level guard/interceptor keeps one state
across tools, resources and prompts; an impl-level guard receives
`method_name: "*"`, matching the controller-wide HTTP semantics. Method-level
decorators remain one built product per member. The generated service uses one
Arc containing the core and all decorator products, with no nested Arc or
per-member decorator container.

## One port per type

A `#[routes]` impl exposes exactly one port, inferred from its members: HTTP
routes make it a `Controller`, `#[tool]`/`#[resource]`/`#[prompt]`/`#[completion]`
members make it an `McpService`. An MCP member next to an HTTP route is a
compile error on the first MCP marker:

```text
`#[tool]`, `#[resource]`, `#[prompt]` and `#[completion]` cannot share an impl
with HTTP routes: one type exposes one port. Move the MCP members to their own
`#[controller]` type over the same beans (docs/features/25-mcp.md § One port per type).
```

To serve the same capability over HTTP and MCP, write one adapter per port over
the same beans. The logic lives in the bean; each adapter only translates its
port's native types (`Path`/`Json` on HTTP, `Params`/`ToolCall` on MCP) into a
call on it:

```rust
#[derive(Clone, Default)]
pub struct CalcService;                       // the domain service: all the logic

#[controller(path = "/api/calc")]
pub struct CalcController { #[inject] calc: CalcService }

#[routes]
impl CalcController {                         // HTTP adapter
    #[get("/add/{a}/{b}")]
    async fn add(&self, Path((a, b)): Path<(f64, f64)>) -> Json<CalcResult> {
        Json(CalcResult { result: self.calc.add(a, b) })
    }
}

#[controller]
pub struct MathTools { #[inject] calc: CalcService }

#[routes]
impl MathTools {                              // MCP adapter
    #[tool(read_only)]
    async fn add(&self, Params(p): Params<AddIn>) -> Json<AddOut> {
        Json(AddOut { sum: self.calc.add(p.a, p.b) })
    }
}

// AppBuilder
.register_controller::<CalcController>()
.register_mcp_service::<MathTools>()
```

Why: this is the hexagonal shape. Each inbound port is its own adapter, so each
keeps its port's native types, its own decorators and its own failure
semantics (HTTP statuses vs `isError` tool results), and neither leaks into the
other; the domain stays in the beans both adapters inject. A type registered
more than once on its port still has one core (the builder's per-type core
store).

- Impl-level `#[pre_guard]`/`#[middleware]`/`#[layer]` are HTTP-only and are
  rejected on an MCP impl.
- `#[routes(group = "…", opt_in)]` applies to MCP members; on an impl without
  one it is a compile error.

`examples/example-mcp` is the worked example (an HTTP controller and MCP
services over one `CalcService` bean, guards, interceptors, `TestApp` e2e
tests).

### Transports: one port, two ways in

The MCP port is served by inbound transports over the same endpoint (one
catalog, one `McpSessions`, one `McpRegistry`, the same guards and
interceptors):

| Transport | Crate feature | Opens a session by | Identity |
|---|---|---|---|
| Streamable HTTP (default) | `mcp` | `POST {mcp.path}` + `initialize` | `mcp.auth` bearer / Basic, struct-level `#[inject(identity)]` per request |
| In-process loopback | `mcp-loopback` (r2e-mcp `loopback`) | `McpLoopback::connect(id, identity)` / `.session(id)…connect()` / `.session_auto()…connect()` | resolved once at connect, carried by every message |

The loopback transport is for code running *inside* the app that needs to call
its own tools as an MCP client — an agent loop, one session per agent thread —
without the network stack. The feature compiles rmcp's client role (no new
crate; HTTP-only apps do not pay for it) and the plugin provides the
`McpLoopback` bean (`#[inject] loopback: McpLoopback`):

```rust
use r2e::prelude::*;
use r2e::r2e_mcp::{CallToolRequestParams, LoopbackIdentity, McpLoopback};

async fn agent_turn(loopback: &McpLoopback, user: AuthenticatedUser)
    -> Result<CallToolResult, Box<dyn std::error::Error>>
{
    let me = McpPrincipal::trusted(user, ["mcp:read".to_string()]);
    let session = loopback
        .connect("agent-thread-42", LoopbackIdentity::Principal(me))
        .await?;
    let result = session.call_tool(CallToolRequestParams::new("add")).await?;
    session.close().await;
    Ok(result)
}
```

`LoopbackSession` derefs to rmcp's `RunningService<RoleClient, ()>`
(`list_all_tools`, `call_tool`, `read_resource`, `get_prompt`, …);
`close()` ends the server side gracefully, dropping it does too.

A loopback session **is** a session: the chosen id is what
`ToolCall::session_id()` reports and `McpSessions::get(id)` finds; guards,
`#[roles]`, `#[tool(scopes)]`, `McpSessionInit`, session-private members and
`notify_list_changed` apply unchanged. Loopback ids never reach HTTP's session
table (to HTTP a loopback id is an unknown id, 404, once a request gets as far
as the session lookup — `mcp.auth`, request scopes and the transport's own
request validation still answer first), and app shutdown cancels loopback
sessions with the HTTP ones.

**Identity at connect.** `connect` takes a `LoopbackIdentity`, resolved once
into the same request parts the HTTP path hands to members (`POST {mcp.path}`,
`Mcp-Session-Id: {id}`):

- `Anonymous` — no identity. Refused (`Unauthorized`) when `mcp.auth` is on,
  like an HTTP request without credentials.
- `Bearer(token)` — validated by the plugin's `McpTokenValidator` (same
  `required-scopes` floor as HTTP). Without `mcp.auth` the plugin validates
  nothing and deposits no principal; the session is anonymous unless a
  service's own struct-level identity scope authenticates the forwarded
  header. Either way the parts carry
  `Authorization: Bearer {token}` (a token that is not a valid header value
  is `Unauthorized`).
- `Principal(McpPrincipal::trusted(user, scopes))` — the caller already
  resolved the user (the agent loop knows whose thread it runs); the process
  vouches for it (`token_hash` is `0`). Members see it as `McpPrincipal`
  through `#[inject(identity)]`, the session binds to its `sub`
  (`McpSessions::for_subject`), `#[roles]` and scopes apply as to a bearer.

Then every service's struct-level request scope runs on those parts, exactly
like the HTTP identity layer: an `#[inject(identity)]` / `#[inject(request)]`
field reading a header the loopback request does not carry rejects the connect
with `LoopbackError::Rejected(status, body)` — that identity is HTTP-only;
keep it on the HTTP adapter or make the field `Option<…>`.

**Request extensions.** Over HTTP, an upstream layer hands context to the
endpoint through `request.extensions_mut()` (a tenant, a workspace, a
correlation id). A loopback session has no such layer, so the caller attaches
the values itself:

```rust
let session = loopback
    .session("agent-42")
    .identity(LoopbackIdentity::Principal(principal))
    .extension(WorkspaceId(7))
    .extension(Plan::Beta)
    .connect()
    .await?;
```

The values are part of the request parts every message of the session
carries, so they read exactly like an HTTP layer's: `ToolCall::extension::<T>()`
(and `ResourceCall` / `PromptCall` / `MethodCall`), `SessionInit::extension`,
`McpView::extension`, an `#[inject(request)]` field, a guard's request parts,
`ExtensionTenantResolver`. One value per type — a second `T` replaces the
first. Identity is not an extension: an `McpPrincipal` passed to
`.extension(..)` is dropped, only `.identity(..)` authenticates the session.
`connect(id, identity)` stays as the short form without extensions.

**A session id you do not choose — `session_auto()`.** An id names exactly
one live session: opening a held id is `SessionInUse`, including from inside
a call that session is carrying. So an id that *means* something to the
handlers (a chat thread, a service key) cannot be the session id as soon as
two sessions stand for the same thing at once — a tool that calls back into
the thread carrying it. Do not fabricate unique ids (`thread#1`, `thread#2`)
to get around it: let the endpoint draw the id, and carry the logical id as
an extension.

```rust
#[derive(Clone)]
pub struct ThreadId(pub String);

let session = loopback
    .session_auto()                                   // the endpoint draws the id
    .identity(LoopbackIdentity::Principal(principal))
    .extension(ThreadId(thread.to_owned()))           // what the handlers read
    .connect()
    .await?;

// In a member:
let thread = call.extension::<ThreadId>();            // the logical id
let session = call.session_id();                      // the drawn transport id
```

- `session_auto()` returns the same builder as `session(id)`: `.identity(..)`,
  `.extension(..)`, `.connect()`.
- The id is drawn at `connect()` by the generator the HTTP transport names
  its sessions with (a random v4 UUID): as unguessable as an
  `Mcp-Session-Id`, and indistinguishable from one. It is claimed like a
  chosen id, so it is never shared with a live session — HTTP or loopback,
  drawn or chosen. One id is drawn per connect: a drawn id that is already
  taken (unreachable in practice) is `LoopbackError::SessionInUse`, like a
  chosen one.
- Read it from `LoopbackSession::id()`; it is what `ToolCall::session_id()`,
  `McpView::session_id()` and `McpSessions::get(id)` use. Any number of live
  sessions may carry the same logical id — nothing in R2E keys on an
  extension.

Custom **headers** are deliberately not settable on a loopback session: a
header is the network's encoding of context an in-process caller already
holds as a value, and an extension can only be attached from inside the
process — nothing a remote client sends can forge one. Code that must serve
both transports reads the extension, and the HTTP side gets it from a layer
that parses the header. The test client mirrors this:
`app.mcp().extension(WorkspaceId(7)).await`.

Other errors: `NotMounted` (`mcp.enabled = false`, connect before the Routes
stage ran, or the router was dropped), `Stateless` (`mcp.stateless = true`
keeps no sessions), `InvalidSessionId` (empty or not header-safe),
`SessionInUse` (a live session holds the id; it is free again the moment that
session is closed, dropped or its connect cancelled — an `McpSession` handle
still held by the app does not keep it), `Handshake` (the `initialize`
exchange failed).

## Dynamic members (per-session lists)

By default every session sees the same list, fixed at boot (modulo the
scope/role filter). Three levers let each session have its own list, for all
three families, and a fourth — the `McpRegistry` bean — changes the list every
session sees. Typed `#[routes]` MCP members stay declared and compile-checked;
what changes at runtime is **which** members a session sees, plus members
built after boot.

Three holders serve one endpoint, in this precedence:

| holder | who writes it | who sees it | key clash |
|---|---|---|---|
| **catalog** — `#[routes]` MCP members | boot only (immutable) | everyone, through groups + scope filter | duplicate = boot panic |
| **session-private** — `McpSession::add_*` | one session's code | that session only | catalog namesake = `Err`; shadows a global namesake for that session |
| **global registry** — `McpRegistry::add_*` | any bean, after boot | every session + sessionless callers | catalog namesake = `Err` (boot panic if added before the mount); no cross-check with session-private members |

### Groups

```rust
#[routes(group = "git", opt_in)]   // every member in "git", hidden until enabled
impl GitTools {
    #[tool]
    async fn git_status(&self) -> &'static str { "clean" }

    #[prompt(group = "review")]        // a member-level group overrides the service's
    async fn review_diff(&self) -> &'static str { "Review the staged diff." }
}
```

- No `group` → implicit, always-on group: existing services are unchanged.
- `group` without `opt_in` → visible by default, can be *disabled* per session.
- `opt_in` requires a `group` (compile error otherwise).
- **Hidden = not callable.** A member of a disabled group answers exactly like
  an unknown one (`-32601` tool, `-32002` resource, `-32602` prompt): no
  enumeration oracle. The scope/role filter still applies on top.

Dynamic members join groups too — `DynamicTool`, `DynamicResource` and
`DynamicPrompt` all have `.group(name)` (visible by default) and
`.opt_in_group(name)` (hidden until enabled), whether the member is
session-private or in the `McpRegistry`:

```rust
registry.add_tool(
    DynamicTool::new("git_blame")
        .opt_in_group("git")                  // joins the catalog's "git" group
        .handler(|p: BlameIn, _call: ToolCall| async move { blame(&p.path) }),
)?;
```

- The name may be a catalog group or one only dynamic members declare. A
  group has one `opt_in` value everywhere it is declared — the catalog, a
  session's private members, the registry — otherwise the add is
  `McpMemberError::GroupMismatch`.
- Group state stays per session, registry members included: a session that
  enables `git` sees the registry's `git` members, the others do not. This
  is how a plugin host ships an opt-in pack to everyone and lets each session
  (or `session_init`) switch it on.
- `enable_group` / `disable_group` on a name no member declares is
  `McpMemberError::UnknownGroup`. In one `SessionToolset`, members are added
  before groups are switched, so a single batch can add a member and enable
  its group. `McpSession::groups()` lists catalog groups, then dynamic ones.
- A stateless request has no session to switch: under `mcp.stateless`, group
  state comes from `session_init` (per request) or a view filter.

### During the session — `McpSession`

A member (tool, resource or prompt) takes `session: McpSession`; the handle is
also on `ToolCall::session` / `ResourceCall::session` / `PromptCall::session`.

```rust
#[tool]
async fn enable_git(&self, session: McpSession) -> Result<&'static str, McpError> {
    session.enable_group("git")?;            // + notifications/tools/list_changed
    Ok("git tools enabled")
}

#[tool]
async fn open_table(&self, Params(p): Params<TableIn>, session: McpSession) -> Result<String, McpError> {
    let name = format!("query_{}", p.table);
    session.add_tool(
        DynamicTool::new(name.clone())
            .description("Run a read-only query")
            .scopes(&["db:read"])            // same gates as #[tool(scopes)] / #[roles]
            .handler(|q: QueryIn, _call: ToolCall| async move { format!("ran {}", q.sql) }),
    )?;
    Ok(name)
}
```

Operations: `enable_group` / `disable_group`, `add_tool` / `remove_tool`,
`add_resource` / `remove_resource` (`DynamicResource::new(uri, name)`),
`add_prompt` / `remove_prompt` (`DynamicPrompt::new(name)`, `Params`-style
arguments from the handler's first parameter), and `apply(SessionToolset)` to
batch several changes behind one notification. A private member whose name
collides with the catalog (even a hidden member) or another private member is
an `Err` (`McpMemberError`), never a panic. Updates are copy-on-write: an
in-flight call keeps the view it started with, and sessions that never change
share one view.

A call knows its session: `ToolCall::session_id()` (also on `ResourceCall`,
`PromptCall`, and `McpSession::id()`) is the transport's `Mcp-Session-Id` as a
cheap-to-clone `SessionId`, `None` for a sessionless request or a hand-built
call. `McpSessions::get(&id)` finds the live handle again later (an audit
trail, a per-session cache keyed on the id). The `initialize` request is the
one that mints the id, so a `McpSessionInit` hook sees `SessionInit::session_id()
== None` during the handshake.

### At open — `McpSessionInit`

```rust
#[derive(Clone)]
pub struct RoleToolsets;

impl McpSessionInit for RoleToolsets {
    async fn init(&self, s: &SessionInit) -> Result<SessionToolset, McpError> {
        Ok(SessionToolset::new().enable_if(s.has_role("dev"), "git"))
    }
}

AppBuilder::new()
    .provide(RoleToolsets)                               // the hook is a bean
    .plugin(McpServer::new().session_init::<RoleToolsets>())
```

Runs once per session, lazily on its first request so the caller's identity
is known (`principal`, `subject`, `has_role`, `has_scope`, `identity::<T>()`,
`header`, `parts`). An `Err` fails that request and is retried on the next.
A missing hook bean is a boot panic.

### From outside — the `McpSessions` bean

The plugin provides `McpSessions` (`#[inject] sessions: McpSessions`):
`get(&session_id)`, `for_subject(sub)`, `all()`, `len()`, each item an
`McpSession`. Use it from an admin endpoint or a `#[consumer]` to change a live
user's toolset. Sessions are held weakly and listed from their `initialize`
handshake on.

### For everyone — the `McpRegistry` bean

The plugin also provides `McpRegistry`: the endpoint-wide dynamic member list.
Inject it anywhere (a `#[consumer]`, an admin controller, a `#[post_construct]`
or `#[on_start]`) to add, replace or remove tools, resources and prompts that
**every** session — and every sessionless caller — serves from then on. This is
the plugin-host story: a runtime that loads tool packs after boot, or an MCP
Apps server that registers `ui://` resources on demand.

```rust
#[derive(Clone)]
pub struct PackLoader {
    #[inject] mcp: McpRegistry,
}

impl PackLoader {
    pub fn load(&self, pack: &Pack) -> Result<(), McpMemberError> {
        // One atomic batch: all or nothing, ONE list_changed per touched family.
        self.mcp.edit(|edit| {
            for tool in pack.tools() { edit.upsert_tool(tool)?; }
            for widget in pack.widgets() { edit.upsert_resource(widget)?; }
            Ok(())
        })
    }

    pub fn unload(&self, pack: &Pack) {
        self.mcp.edit(|edit| {
            for name in pack.tool_names() { edit.remove_tool(name); }
            Ok(())
        }).expect("removals cannot fail");
    }
}
```

- One-shot methods: `add_tool` / `upsert_tool` / `remove_tool` (and the
  `_resource` / `_prompt` triples, resources keyed by URI, templates by their
  URI text); reads: `has_tool`, `has_resource`, `has_prompt`, `tool_names`,
  `is_empty`. `edit(|e| …)` batches several changes behind one notification
  and runs under the registry's write lock — keep the closure synchronous.
- `upsert_*` replaces a registry member of the same key; `add_*` fails on any
  namesake (`McpMemberError::Duplicate`). A **catalog** key is never
  overridable: the add fails, and a member added *before* the endpoint is
  mounted that clashes with the catalog panics at boot like any duplicate.
  Scope requirements without `mcp.auth` fail the same way the catalog would.
- Every change broadcasts `notifications/<family>/list_changed` to every live
  session (legacy sessions via their peer) and to sessionless
  `subscriptions/listen` streams, with **no per-session work**: sessions are
  not rebuilt. The handler merges the session view and the registry view at
  request time, so a change costs O(global members), not O(sessions × members),
  and with no global member the list hot path is unchanged (one clone of the
  session's visible list).
- A session-private member with the same key as a global one **wins for that
  session** (resolution and lists; the global one is hidden there). There is
  no cross-check at add time: the two holders belong to different code and
  cannot break each other.
- The registry works before the mount (members are validated when the catalog
  appears), under `mcp.stateless` (served per request) and with
  `mcp.enabled = false` (accepts members, serves nothing). The endpoint is
  mounted even when no `#[routes]` MCP service is registered, so a
  registry-only server is a valid shape.

### Per request — `McpViewFilter`

The three levers above are session state: decided once, changed explicitly.
When visibility must follow the **request** — a tenant or plan resolved by an
upstream layer, a right that changes mid-session, a stateless deployment —
install a view filter:

```rust
#[derive(Clone)]
pub struct PlanFilter;

impl McpViewFilter for PlanFilter {
    fn visible(&self, member: McpMember<'_>, view: &McpView<'_>) -> bool {
        // Members tagged `_meta.beta` exist only for beta plans.
        let beta_only = member.meta().is_some_and(|meta| meta.contains_key("beta"));
        !beta_only || view.extension::<Plan>().is_some_and(|plan| plan.beta)
    }
}

AppBuilder::new()
    .provide(PlanFilter)                                   // the filter is a bean
    .plugin(McpServer::new().view_filter::<PlanFilter>())
```

- The filter is asked about every member the session would otherwise serve —
  catalog, session-private and registry; tools, resources (templates
  included) and prompts — on every list **and** every lookup. A member it
  hides answers exactly like an unknown one (`-32601` / `-32002` / `-32602`),
  for `resources/subscribe` and completion too: no enumeration oracle, and
  no way to call what the list does not show.
- It only narrows. Groups and the scope/role filter apply first; the filter
  cannot reveal a member they hide.
- **Listed vs. reachable.** `visible` answers "does this member exist for
  this request?". A second method, `listed` (default `true`), answers "does
  it appear in the lists?": it is consulted by `tools/list`,
  `resources/list`, `resources/templates/list` and `prompts/list` only, and
  only about members `visible` accepted. Override it to keep a catalog short
  while every member still answers by name:

  ```rust
  fn listed(&self, member: McpMember<'_>, _view: &McpView<'_>) -> bool {
      // Members tagged `_meta.unlisted` are reached by name only.
      !member.meta().is_some_and(|meta| meta.contains_key("unlisted"))
  }
  ```

  Because a list is `visible && listed`, it can never advertise a member a
  lookup would not find, and a filter that leaves `listed` alone behaves as
  before: hidden at list and at lookup. `listed` is curation, not access
  control — whoever knows the name can call; put access rules in `visible`,
  guards or scopes. An unlisted session-private member still shadows its
  registry namesake.
- **A decision over the whole list.** `listed` is asked per member, with no
  view of the others. When the list decision is a ranking (the top N by
  usage) or needs something resolved once per request rather than once per
  member (the caller behind the token), override `listed_all` instead — it
  is called **once per list request** with every member the list would
  otherwise carry and returns one `bool` per member:

  ```rust
  fn listed_all(&self, members: &[McpMember<'_>], view: &McpView<'_>) -> Vec<bool> {
      let usage = self.usage.of(view.subject());          // once per list
      let mut ranked: Vec<usize> = (0..members.len()).collect();
      ranked.sort_by_key(|&i| std::cmp::Reverse(usage.count(members[i].name())));
      let mut keep = vec![false; members.len()];
      for &i in ranked.iter().take(20) {
          keep[i] = true;
      }
      keep
  }
  ```

  - `members` is one family per call (`tools/list`, `resources/list`,
    `resources/templates/list` or `prompts/list`), in list order — the
    session's members, then the registry's — after groups, `visible`,
    shadowing and `mcp.auth.filter-members`: exactly what the list would
    show if every answer were `true`. It is not called when that is empty.
  - The default asks `listed` about each member, so a per-member filter
    needs no change. An override replaces `listed` (nothing else calls it).
  - A result shorter than `members` leaves the uncovered members out; extra
    entries are ignored.
  - **Pagination.** Under `mcp.page-size` the hook always sees the **whole**
    list, never a page: each page request recomputes the list, calls
    `listed_all` once, and cuts the page from the result. Keep the decision
    stable between pages — a result that differs changes the list the cursor
    fingerprints, so the cursor is refused (`-32602`) and the client restarts
    from the first page; two pages are never cut from two different
    decisions.
  - Same contract as `listed`: synchronous, no I/O, curation only — every
    member handed to it still answers by name. `subscriptions/listen` serves
    no list (it forwards `list_changed` and resource updates, the latter
    checked with `visible`), so it never calls either method.
- `visible` is synchronous and on the hot path (once per member per list):
  no I/O, no locks held across calls. Resolve what it needs upstream — an
  HTTP layer or a loopback `.extension(..)`, `session_init` — and read it
  from the view.
- `McpMember` is the route itself: `name()` (tool or prompt name, resource
  URI or template text), `group()`, `meta()`, `requirements()` (declared
  scopes and roles), `is_tool()` / `is_resource()` / `is_prompt()`,
  `as_tool()`. `McpView` is the caller: `session_id()`, `is_persistent()`
  (`false` for a sessionless request), `is_group_enabled(name)`, `principal()`,
  `subject()`, `has_role`, `has_scope`, `identity::<T>()`, `extension::<T>()`,
  `header(name)`, `parts()`.
- A session-private member the filter hides does not shadow a registry
  namesake: the caller is served the registry one, if the filter admits it.
- The endpoint cannot know when the filter's answer changes. When it does
  for a live session (a plan upgrade), call `McpSession::notify_list_changed()`
  on it (through `McpSessions`) so the client re-lists. Legacy resource
  subscriptions are checked when they are taken, not on each update.
- The bean is resolved at startup (`override_bean` works in tests); a missing
  one aborts startup.

### Security, capabilities, stateless

- A session is **bound to the principal that opened it** (`sub`). Under
  `mcp.auth`, the same session id presented with another subject's token is
  refused by the auth layer on every method — `POST`, the standalone SSE
  `GET` and `DELETE` — with rmcp's own `404 Not Found: Session not found`,
  byte-identical to an unknown id (no oracle that the session exists; the
  client recovers by re-initializing). The handler keeps a JSON-RPC `-32600`
  "belongs to another principal" check as a backstop.
  A session restored from an `McpSessionStore` keeps that binding: the
  record carries the subject, and an instance that does not hold the session
  restores it only for the subject that opened it — any other caller gets
  the same `404`. The match is exact: a session opened anonymously is not
  restored for an authenticated caller and vice versa, on the endpoint and
  across instances alike. Only identities that yield a subject (an
  `AuthenticatedUser`-like JWT identity, `mcp.auth`) bind a session; an app
  identity without one leaves the session unbound and admitted for any caller.
- All three families (with `listChanged: true`) and completion are always
  advertised, even when initially empty: `McpRegistry` can add members at any
  time, stateless or not. Changes are pushed to legacy sessions via their
  peer and to 2026 `subscriptions/listen` streams that accepted
  `*_list_changed`, one notification per touched family.
- `mcp.stateless: true`: groups, `session_init` and `McpRegistry` work
  (recomputed per request); a member taking `McpSession` is a boot panic,
  since a mutation would not outlive its request.

## Configuration (`mcp.*`)

All keys optional; builder methods (`McpServer::new().with_path(...)` etc.)
take precedence over config.

```yaml
mcp:
  path: /mcp                  # literal path, no trailing slash / captures
  enabled: true               # false → endpoint not mounted (registration still compiles)
  name: my-server             # serverInfo.name    (default: CARGO_PKG_NAME)
  version: "1.2.3"            # serverInfo.version (default: CARGO_PKG_VERSION)
  instructions: "..."         # advertised usage instructions
  sse-keep-alive-secs: 15     # 0 disables keep-alive pings
  stateless: false            # true → no MCP sessions
  json-response: false        # true (stateless only) → plain application/json responses
  max-protocol-version: "2025-11-25" # cap the MCP revisions served (default: all known)
  elicitation-timeout-secs: 300 # how long an elicitation waits for the user
  request-state-key: ${MCP_REQUEST_STATE_KEY} # ≥ 32 bytes; elicitation for 2026-07-28 clients (MRTR)
  mrtr-max-rounds: 10         # rounds of input one call may take
  page-size: 100              # paginate the */list results (unset/0 = one page)
  session:
    idle-timeout-secs: 300    # close an HTTP session idle this long (0 = never)
    store-ttl-secs: 1800      # lifetime of a persisted session record (needs a store)
  allowed-hosts: [api.example.com]   # DNS-rebinding protection — see below
  allowed-origins: []         # reject browser requests from other Origins
  cors:
    allowed-origins: [https://claude.ai] # origins granted browser CORS access
  max-request-body-bytes: 4194304
```

The two origin lists have different jobs. `mcp.allowed-origins` is the
transport-level request rejection list (empty disables that check), while
`mcp.cors.allowed-origins` controls the CORS response headers. CORS defaults
to `https://claude.ai` and `https://claude.com`, plus localhost origins under
the `dev` profile.

**Mounting and app middleware.** `McpServer` mounts the endpoint (and, with
`mcp.auth`, the public well-known routes) in the **Routes** stage, like a
controller route. Every app-wide layer therefore wraps `/mcp` as it wraps the
rest of the router. Each of these layers sits in its
[`LayerSlot` band](./26-http-stack.md), whatever the install order:

- `HttpTrace` in `Trace`;
- metrics in `Metrics`;
- the `Cors` plugin, or a hand-built CORS layer installed with `with_layer_in(LayerSlot::Cors, ..)`, in `Cors`;
- app-wide auth or API-key gates in `Auth`;
- layers added with `with_layer` / `add_layer` in `App`.

As a result: MCP requests (including the
long-lived SSE `GET`) get a trace span, a request summary line and metrics, and
an app-wide auth layer gates `/mcp` and the well-known routes too. Exempt those
paths in such a layer when the MCP endpoint is meant to be reached with
`mcp.auth` alone. The MCP service keeps its own CORS layer around its auth
layer, so a `401` challenge stays readable by browser clients.

**Double CORS.** An app CORS layer (the `Cors` plugin, or a hand-built layer
installed with `with_layer_in(LayerSlot::Cors, ..)` / `add_layer_in`) sits
*outside* the MCP one and answers preflights (`OPTIONS /mcp`) before the MCP layer sees
them, so `mcp.cors.allowed-origins` no longer decides those. When the app has
its own CORS layer, configure it for MCP browser clients:

- allowed origins: the MCP client origins (`https://claude.ai`,
  `https://claude.com`, the Inspector's localhost origin…);
- allowed request headers: `authorization`, `content-type`,
  `mcp-protocol-version`, `mcp-session-id`, `last-event-id`;
- exposed response headers: `mcp-session-id`, `www-authenticate`.

Missing any of these, a browser client cannot open or resume a session or
read the auth challenge.

**Protocol version cap.** By default the server speaks every MCP revision
its rmcp supports (`2024-11-05` … `2026-07-28`). `mcp.max-protocol-version`
(or `McpServer::max_protocol_version(ProtocolVersion::V_2025_11_25)`, the
builder wins) caps that at one revision, so a server can stay on the
`initialize`-handshake protocol while a client fleet is validated against the
sessionless `2026-07-28` flow. One cap drives three places: `server/discover`
lists only the revisions up to it, `initialize` negotiates within it (a client
asking for a newer revision gets the newest capped one that has a handshake),
and a sessionless request whose `_meta` names a newer revision fails with
JSON-RPC `-32022` (`Unsupported protocol version`, `data.supported` = the
capped list). The value must be a known revision: anything else (`2027-01-01`,
`latest`) fails at boot listing the known ones. Independent of `mcp.stateless`.

**Client disconnects under `stateless`.** Each stateless request runs its own
rmcp service. When the client closes first — typically a `subscriptions/listen`
SSE stream dropped after the client's idle period — rmcp ≤ 3.8 logs the drain
at ERROR (`failed to send pending response during drain`). Nothing leaks: the
response simply has no reader. `McpServer::setup` contributes
`r2e_mcp::rmcp_noise()` — one `Suppress::error(target, message)` layer per
known event — and `build_state()` installs them with the subscriber: the event
is vetoed for the console and every sibling layer, OpenTelemetry included.
The rules go away once the upstream fix is R2E's minimum rmcp.

An application that installs **its own** `tracing` subscriber (before the
builder, to log its bootstrap, or because it sets `tracing.enabled: false`)
does not get them: a layer cannot be added to a subscriber that is already
installed, and `build_state()` says so with one WARN (`… tracing layer(s)
ignored (McpServer: 2) …`). Add them to your own stack — anywhere in it, a
`Suppress` vetoes the event for every layer:

```rust,ignore
use tracing_subscriber::prelude::*;

tracing_subscriber::registry()
    .with(r2e_mcp::rmcp_noise())             // r2e::r2e_mcp::rmcp_noise() through the facade
    .with(tracing_subscriber::fmt::layer())
    .init();
```

and set `tracing.enabled: false` so R2E knows the subscriber is yours (it
also silences the WARN). If the early install only exists to see bootstrap
logs, the alternative is to drop it: `let _boot = r2e::capture_boot_logs();`
first in `main` buffers them until `build_state()` installs the subscriber.

**Session idle timeout.** rmcp's session worker ends an HTTP session after
`mcp.session.idle-timeout-secs` (or `McpServer::with_session_idle_timeout`)
without JSON-RPC traffic in either direction; the default is rmcp's 300 s and
`0` means never. SSE keep-alive pings are not traffic and do not reset the
timer, so a tool call that stays silent longer than the timeout is cut
mid-flight and the client's next request on that `Mcp-Session-Id` is answered
`404`: set the timeout above your longest tool call, or `0` and rely on
`DELETE` / shutdown to end sessions. `McpSessions` and the auth layer's
session bindings only observe sessions through weak references and are pruned
once the worker is gone. Loopback sessions have no transport worker and no
idle timeout.

**Session persistence (`mcp.session.store-ttl-secs`).** An HTTP session is
local to the process that opened it: after a restart, a deployment, or on
another instance behind a load balancer without session affinity, every
`Mcp-Session-Id` is unknown (`404`) and clients must re-initialize. An
`McpSessionStore` lets a session outlive its process. The store is an R2E
trait (`load` / `store` / `delete` over opaque bytes with a TTL; rmcp's own
session types stay internal), set with `McpServer::with_session_store(..)` or
provided as an `Arc<dyn McpSessionStore>` bean (the builder wins).
`InMemoryMcpSessionStore` ships for development and tests; a deployment
implements the trait over Redis, SQL, … With a store:

- The handshake (`InitializeRequestParams` + the subject) is written at
  `initialize`, before the client sees its id, with
  `mcp.session.store-ttl-secs` (`McpServer::with_session_store_ttl`, default
  30 minutes; `0` is a boot error). A request on an active session past the
  record's half-life re-arms it, so a session in use never expires in the
  store; one that goes quiet does, `store-ttl-secs` after its last traffic.
- A request naming a session this process does not hold — the worker ended on
  idle timeout, the process restarted, or it is another instance — rebuilds
  the session from the record: rmcp replays `initialize`, `McpSessionInit`
  runs again with `SessionInit::is_restored() == true` and the id already
  known, and `McpSessions` lists it on that instance.
- The record carries the subject that opened the session, and only that
  subject restores or deletes it (an anonymous record is not restorable by an
  authenticated caller, nor the reverse). A foreign caller gets rmcp's
  `404`, byte-identical to an unknown id; a foreign `DELETE` is answered as
  usual but leaves the record intact. The owner's `DELETE` removes it.
- Fail-closed: a `load` error answers `500` (rmcp's own), an unreadable or
  older-format record is treated as absent (`404`), and a `store` error is
  logged and keeps the session local to the process. No session logic lives
  in the HTTP layer: rmcp decides what is served, the store only answers
  its restore/persist/delete calls, so `406`/`415`/`400` keep their
  precedence and a stateless-mode request never consults the store (a store
  with `mcp.stateless = true` is a boot error).

What a restored session keeps: the handshake, the `session_init` toolset
(recomputed), the owner. What it loses: members added with
`McpSession::add_*`, resource subscriptions, in-flight elicitations, and the
SSE event stream (`Last-Event-ID` replay) — the restoring instance starts a
fresh worker. Loopback sessions are never written. Known limits: two
instances restoring the same id concurrently each hold a copy that diverges
from there; a `DELETE` served on one instance does not evict the session an
other instance already holds (it ends there on idle timeout), and a backend
`delete` failure leaves only a local tombstone (the record stays restorable
elsewhere until its TTL); a re-arm write in flight on one instance can outlive
a `DELETE` served on another (within one instance the write is cancelled).
Concurrent restores of one id on one instance are serialized by rmcp, which
has two consequences: a foreign caller whose restore is refused poisons an
owner's restore waiting on it, plus the one scheduler tick rmcp takes to
forget the attempt (the owner's next request restores normally); and a
foreign waiter on a restore that succeeds has its request executed on the
restored session before its answer is withheld (notifications are delivered,
and a foreign `DELETE` closes the local copy while the record survives for
the owner).

**Pagination.** With `mcp.page-size` (or `McpServer::with_page_size`) set,
`tools/list`, `resources/list`, `resources/templates/list` and `prompts/list`
return at most that many entries plus a `nextCursor`. The cursor is bound to
the caller's visible list and subject: when the list changes (a group
toggled, a private member added) or another caller replays it, the request
fails with `-32602` and the client restarts from the first page, as the
`list_changed` notification already asks it to. Cursors need no session, so
they work under `mcp.stateless`. They are not secrets: a forged offset can
only page the caller's own list. Each page costs one pass over the caller's
visible list, which is fine up to thousands of members.

**`allowed-hosts` matters in deployment**: rmcp's default `Host` allowlist is
loopback-only, so an MCP endpoint behind a proxy or public hostname silently
403s every request until `mcp.allowed-hosts` names the public hostname(s).
R2E warns at boot when the bind host is non-loopback and the key is unset.
An empty list, an empty entry or a padded entry (`"api.example.com "`) is a
boot error: rmcp reads an empty list as "no `Host` check at all", so
`allowed-hosts: []` would turn the protection off, and it compares `Host` byte
for byte, so a padded entry would 403 every request.

## Sharded serving & shutdown

- `server.workers: N` (SO_REUSEPORT): the session map, dispatch table and
  schema cache are built once and shared — a session initialized on one
  worker is usable from every worker.
- Graceful shutdown (`Ctrl-C`, `StopHandle::stop()`): a dedicated cancel
  token relayed from the app shutdown token terminates all live sessions and
  SSE streams, so drain never hangs on a long-lived stream.

## Testing

`r2e` feature `mcp-testing` (or `r2e-mcp` feature `testing`) gives `TestApp`
an MCP client — a **real session** on the mounted endpoint, in process (the
loopback transport), the MCP counterpart of `app.get("/…").as_user(…)`:

```rust
use r2e::r2e_mcp::testing::{McpNotification, McpTestExt};

#[r2e::test(app = McpApp)]
async fn adds(app: TestApp) {
    let mcp = app.mcp().await;                               // anonymous
    let sum: CalcResult = mcp.call_tool("add", json!({ "a": 2.0, "b": 3.0 })).await.unwrap();
    assert_eq!(sum.value, 5.0);

    let admin = app.mcp().as_user("alice", &["admin"]).with_scopes(&["mcp:write"]).await;
    assert!(admin.tool_names().await.contains(&"add".to_string()));
}
```

**Identity.** `app.mcp()` is anonymous. `.as_user(sub, roles)` mints a bearer
from the app's `TestJwt` (the one `TestApp::boot` wires, or `.with_jwt(jwt)`)
and sends it through the endpoint's real token validator — the same path as
HTTP, so `#[roles]`, `#[tool(scopes)]`, struct-level identities and list
filtering behave identically. The token's `aud` carries the endpoint's
resource URI in addition to the app-wide test audience, so no
`TestJwt::for_resource` is needed on the client side. `.with_scopes(&[…])`
adds OAuth scopes; `.bearer(token)` sends a hand-built token (expired, wrong
audience…); `.as_principal(principal)` skips validation. `.await` panics on a
refused connection — use `.try_connect().await` to assert the refusal
(`Err(LoopbackError)`), e.g. an anonymous connect with `mcp.auth` on.

**Calls.**

| Method | Returns |
|---|---|
| `list_tools()` / `tool_names()` | the caller's tools, all pages, in listing order |
| `call_tool::<Out>(name, args)` | `Out` decoded from `structuredContent`, else from the first text block |
| `call_tool_text(name, args)` | the text blocks, joined |
| `call_tool_raw(name, args)` | the `CallToolResult` (`isError` results included) |
| `list_resources()` / `list_resource_templates()` / `read_resource(uri)` / `read_resource_text(uri)` / `read_resource_raw(uri)` (whole result: `ttl_ms`, `cache_scope`, `meta`) | resources |
| `list_prompts()` / `get_prompt(name, args)` | prompts |

`args` is any `Serialize` producing a JSON object (`json!({…})`, a struct) or
`()` for none. Failures are values, `McpTestError`: `Rpc { code, message,
data }` (unknown tool `-32601`, invalid params `-32602`, a guard / role /
scope refusal `-32600` with `data: "forbidden"`), `Tool(result)` (`isError:
true`; `err.tool_error_text()`), `Decode { .. }`, `Transport(..)`.
`err.code()` reads the JSON-RPC code.

**Notifications.** The client records what the server pushes:
`mcp.notifications()`, `mcp.wait_for(|n| …).await` (5 s, panics) and
`mcp.wait_for_within(timeout, |n| …).await` (`None` on timeout — the way to
assert an absence) over `McpNotification::{ToolListChanged,
ResourceListChanged, PromptListChanged, ResourceUpdated { uri }, Progress {
.. }}`. rmcp dispatches notification handlers concurrently: arrival order is
not send order, so assert on sets (or sort), not sequences. The rmcp client
attaches a progress token to every request, so `Progress::is_requested()` is
always `true` under this client.

```rust
let mcp = app.mcp().await;
mcp.call_tool_text("enable_scientific", ()).await.unwrap();
mcp.wait_for(|n| *n == McpNotification::ToolListChanged).await;
```

Each `app.mcp()` is its own session (`mcp.session_id()`, overridable with
`.session_id("…")`), visible through `McpSessions`; `mcp.session()` exposes
the underlying `LoopbackSession` for anything the helpers do not cover, and
`mcp.close().await` ends it. `r2e-test` does not depend on `r2e-mcp`: the
client lives in `r2e_mcp::testing` and reaches `TestApp` through the
`McpTestExt` extension trait.

**When to stay on raw HTTP.** What the client bypasses is the HTTP envelope,
so tests *about* that envelope keep POSTing JSON-RPC to the endpoint (`accept:
application/json, text/event-stream`, `host: localhost`, SSE `data:` events,
the `initialize` → `Mcp-Session-Id` → `notifications/initialized` dance): the
401 + `WWW-Authenticate` challenge, the well-known routes, host/origin
checks, and guards reading transport headers (an `x-api-key` guard sees no
such header on a loopback session). `examples/example-mcp/tests/mcp_e2e.rs`
shows both styles; `r2e-mcp/tests/server/test_client.rs` is the client's own
suite.

## Auth — OAuth 2.1 resource server (`mcp.auth.*`)

Two YAML keys turn the endpoint into a spec-compliant OAuth 2.1 resource
server for **any** OIDC IdP:

```yaml
server:
  public-url: https://api.example.com      # the app's external origin
mcp:
  auth:
    issuer: https://id.example.com/realms/acme
    public-client-id: mcp-public           # optional; presence enables the DCR shim
```

Everything else derives from `{issuer}/.well-known/openid-configuration`:
JWKS URL, endpoints, algorithms. No `mcp.auth` section ⇒ unauthenticated
server (local dev). Remove the `mcp.auth` section to disable authentication.

What you get, with zero additional code:

- **Bearer validation** on every MCP request: local JWT verification against
  the IdP's JWKS (zero network per request), audience bound to the canonical
  resource URI (RFC 8707), issuer + expiry + algorithm checks.
- **401 challenges** with `WWW-Authenticate: Bearer resource_metadata="…"`
  (RFC 9728) — MCP clients (Claude, Inspector) bootstrap the whole OAuth
  flow from this header.
- **Protected-resource metadata** at
  `/.well-known/oauth-protected-resource[{mcp.path}]` (public, CORS-open,
  cached). "Public" means `mcp.auth` does not gate it: an app-wide auth layer
  installed with `add_layer` wraps it like any route (see "Mounting and app
  middleware" above), so exempt it there.
- **Static DCR shim** (when `public-client-id` is set): the server mirrors
  the IdP's authorization-server metadata and serves a
  `POST {mcp.path}/oauth/register` endpoint that hands every client the same
  pre-created public client id. This is what makes Keycloak (anonymous DCR
  blocked), Google, Entra and Okta (no DCR) work with clients that expect
  RFC 7591. **The shim registers nothing** — redirect URIs must already be
  configured on the IdP client; requested ones are filtered against
  `redirect-uri-allowlist` (default: localhost any-port, the Claude
  callbacks, the MCP Inspector). The registration response echoes the
  advertised scopes as `scope`; set `mcp.auth.scopes-supported` (or
  `required-scopes`) when the shim is on — without it clients pick a scope of
  their own and the IdP typically answers `invalid_scope`, so boot logs a
  WARN naming the key. To hand different clients different ids, see
  "Several public clients" below.
- **Authorize-redirect shim** (when `extra-authorize-params` is set): the
  mirrored metadata's `authorization_endpoint` points at
  `GET {mcp.path}/oauth/authorize`, which merges the configured params into
  the client's query (server config wins over client-sent duplicates) and
  302-redirects to the IdP's real endpoint. This is how Auth0 gets its
  `audience=` and Google its `access_type=offline` from clients that don't
  know to send them.
- **IdP outages are 503, not 401** — clients aren't sent into a re-auth loop
  when JWKS/discovery are briefly unreachable (stale-if-error caches on
  both).

### Several public clients (`public-clients`)

One IdP client for every MCP client means one set of redirect URIs, one
consent policy and one audit identity for a hosted SaaS agent and a CLI on a
developer laptop alike — and `http://localhost:*` allowed on the client your
SaaS integrations use. Declare one IdP client per client family instead; the
shim picks the id from the redirect URIs the caller asks for:

```yaml
mcp:
  auth:
    issuer: https://id.example.com/realms/acme
    public-clients:
      - client-id: mcp-saas
        redirect-uri-allowlist:
          - "https://claude.ai/api/mcp/auth_callback"
          - "https://claude.com/api/mcp/auth_callback"
          - "https://chatgpt.com/connector_platform_oauth_redirect"
          - "https://dust.tt/*"
      - client-id: mcp-local-cli
        redirect-uri-allowlist: ["http://127.0.0.1:*", "http://localhost:*"]
        allowed-scopes: ["mcp", "mcp:read"]   # optional, defense in depth
    enforce-azp: true                          # optional
```

**Registration.** `POST {mcp.path}/oauth/register` answers with the
`client_id` of the **first** entry whose `redirect-uri-allowlist` covers
**every** requested `redirect_uris`. A request whose URIs are split across
entries, or that no entry covers entirely, is refused with
`400 invalid_redirect_uri` — never answered with a subset (in the
single-client form, URIs off the allowlist are dropped from the answer; here
that would hand the caller a client id that cannot use them). A
`redirect_uris` entry that is not a string is refused the same way. The
answer's
`scope` is the entry's: its `scopes` when set, else `scopes-supported`
narrowed to its `allowed-scopes`, else `scopes-supported`.

Per-entry keys:

| Key | Meaning |
|---|---|
| `client-id` | the pre-created public client on the IdP (required, unique) |
| `redirect-uri-allowlist` | patterns this client answers for (required — the single-client default list does NOT apply); `:*` = any port, trailing `*` = prefix |
| `scopes` | `scope` echoed by the registration answer (must fit `allowed-scopes`) |
| `allowed-scopes` | cap on the effective scopes of a token issued to this client |

`public-client-id` remains the single-client form and behaves exactly as
before; setting it together with `public-clients` (or the top-level
`redirect-uri-allowlist` together with `public-clients`) is a boot error.
`audience: client-id` accepts every declared id. The shim still registers
nothing: each client must exist on the IdP with its redirect URIs.

**Validation.** Choosing the id at registration is advisory — any client can
run the flow with any public client id it knows. Two keys make the split
binding on the token:

- `enforce-azp: true` — a bearer token whose `azp` claim (`client_id`,
  RFC 9068, when the token has no `azp`) is not a declared client, or names
  none, is a 401 (`cause=claims`). Off by default: tokens minted for other clients of the
  same issuer (service accounts, a direct-grant test client) keep working.
  Requires declared clients (either form).
- `allowed-scopes` on an entry — the effective scopes of a token issued to
  that client are `token scopes ∩ allowed-scopes`. Everything downstream sees
  the effective scopes: `required-scopes`, `#[tool(scopes)]`,
  `filter-members`. Without `enforce-azp`, a token naming no client or an
  undeclared one is not restricted — boot logs a WARN.

A present `azp` that is not a non-empty string (an array, a number, `""`) is
never replaced by `client_id`: with `enforce-azp` or any `allowed-scopes`
configured, such a token is a 401 (`cause=claims`).

`allowed-scopes` caps **scopes only**. Roles (`#[roles]`, `roles-claim`,
realm/client roles) and the raw claims a guard reads through
`Identity::claims()` are left as the token carries them — restrict roles on
the IdP, per client. Because of that, `allowed-scopes` together with a
`roles-claim` that names the scope claim (`scope-claim`, or `scope` / `scp`
by default) is a boot error: the stripped scopes would come back as roles.

Both apply to bearer tokens on HTTP and on the loopback transport, whatever
the validator (JWT, introspection, a pinned or custom one) — never to HTTP
Basic or a trusted loopback principal. Neither can be enforced with
`token-validation: userinfo` (the userinfo response does not name the
client): that combination is a boot error. `McpPrincipal::client_id()` reads
the same claim in a tool.

### Auth logs

Operators can diagnose a failing OAuth flow from the server logs alone. No
log line carries a token or credential bytes.

| Event | Level | Message | Fields |
|---|---|---|---|
| Request without `Authorization` (the normal first leg of every OAuth flow) | DEBUG | `MCP request without credentials; …` | — |
| Credentials presented and refused, IdP unreachable | WARN | `MCP request rejected` | `cause`, `status`, `reason` (the wire `error_description`), `detail` |
| Every MCP request | DEBUG | `MCP request` | `http_method`, `rpc_method`, `status`, `auth`, `azp` (the client the token was issued to, when it names one) |
| Every DCR shim call | INFO (201) / WARN (refused, or redirect URIs dropped) | `DCR shim registration …` | `status`, `client_id` (the client the shim answered with), `client_name` (clipped), `redirect_uris`, `rejected_redirect_uris` (count) + `rejected_sample`, `split_across_clients` (refusal with `public-clients`), `scope` |

`cause` is one of `malformed_header`, `malformed_token`, `missing_kid`,
`unknown_kid`, `algorithm_refused`, `invalid_signature`, `token_expired`,
`claims` (issuer/audience/`nbf`/required claim, or `enforce-azp`), `signing_key_unusable`,
`insufficient_scope` (`detail` = the missing scopes), `invalid_origin`,
`basic_credentials`, `jwks_unavailable` / `upstream_unavailable`, or
`invalid_token` for a custom/opaque validator (its `reason` is specific). The
client still only sees the coarse `error_description`.

The `MCP request` line complements `HttpTrace`'s `request completed` summary
(emitted inside its span, so it carries the `request_id`): `rpc_method` is the
JSON-RPC method of a `POST` (`initialize`, `tools/call`, …; `batch`, `other`
for an unknown method). The body is tapped as rmcp reads it, never read ahead
of it: `-` means rmcp did not read it (rejected on headers or credentials) or
it exceeded `mcp.max-request-body-bytes`. `auth` is `authenticated`, the
rejection `cause`, or `none` without `mcp.auth`.

### HTTP Basic (`mcp.auth.basic.*`)

One static credential pair, for deployments where an OAuth issuer is overkill:
a private agent runtime, a gateway that already terminates the user-facing
auth, a staging box.

```yaml
mcp:
  auth:
    basic:
      username: agent
      password: ${MCP_PASSWORD}      # interpolate, never a literal
      realm: mcp                     # optional (default `mcp`)
      roles: [operator]              # optional — what #[roles] sees
      scopes: [mcp, db:read]         # optional — what required-scopes / #[tool(scopes)] see
```

- Stands alone (no `issuer` ⇒ no PRM document, no discovery, no shim: the 401
  challenge is `WWW-Authenticate: Basic realm="mcp"`) or **composes with
  OAuth** — the `Authorization` scheme selects the path per request, and a
  401 then carries both challenges.
- The principal is built once at boot: `sub` = `username`, roles and scopes
  from the section; `#[tool(scopes)]`, `#[roles]` and `required-scopes` apply
  exactly as to a token. A request costs a base64 decode and two constant-time
  compares (a wrong user costs what a wrong password costs — no oracle).
- Boot validation: non-empty `username` without `:` (RFC 7617), non-empty
  `password`, printable `realm`. With neither `issuer` nor `basic`, the
  `mcp.auth` section is a boot error.
- A missing `Authorization` header is 401 `missing credentials`; an unknown
  scheme is 401 `invalid_token`.

### The canonical resource URI

The token audience, the PRM `resource` and the challenge URL all use one
canonical URI, resolved in order:

1. `mcp.auth.resource` (explicit),
2. `{server.public-url}{mcp.path}` (recommended),
3. dev/test fallback `http://{host}:{port}{mcp.path}` — only under the
   `dev`/`test` profile or a loopback bind, with a boot `warn!`,
4. otherwise a boot error naming the keys to set.

It is canonicalized once (lowercased scheme/host, default port dropped, no
trailing slash/query/fragment) and never derived from `Host` /
`X-Forwarded-*` headers (attacker-controlled).

### Per-tool authorization

```rust
#[routes]
impl AdminTools {
    #[tool(scopes = "mcp:read")]                      // must hold ALL listed scopes
    async fn read_data(&self) -> &'static str { "data" }

    #[tool(any_scopes = ["mcp:admin", "mcp:write"])]  // at least ONE
    async fn flexible(&self) -> &'static str { "ok" }

    #[tool]
    #[roles("admin")]                                 // same guard as HTTP routes
    async fn admin_only(&self, #[inject(identity)] principal: McpPrincipal) -> String {
        format!("admin:{}", principal.user.sub)
    }
}
```

- Server-wide `mcp.auth.required-scopes` → HTTP 403 + `insufficient_scope`
  challenge naming the missing scopes.
- `#[tool(scopes/any_scopes)]` → JSON-RPC-level denial with agent-actionable
  text ("re-authorize requesting them"), checked before identity/guards.
- Declaring `scopes`/`any_scopes` while `mcp.auth` is absent or disabled is a
  boot error; a scoped member can never silently become public.
- `#[roles]` / `#[all_roles]` → the shared `RolesGuard` over the validated
  principal's roles — identical semantics to HTTP routes.
- `tools/list` is filtered by the caller's scopes/roles by default
  (`mcp.auth.filter-members: false` lists everything; invocation checks still
  apply). The filter is also on when a service declares a struct-level
  identity (below): that identity is the caller the lists are filtered for.
- `#[inject(identity)]` reads the caller — see **Identity** below.

### Identity

An `#[inject(identity)]` parameter on a `#[tool]`, `#[resource]`, `#[prompt]`
or `#[completion]` member is extracted **exactly like an HTTP route's
identity**: through `FromRequestPartsVia` against the application state, on
the transport request's parts. Whatever works on a `#[routes]` handler works
here:

| identity type | where it comes from |
|---|---|
| `McpPrincipal` | the principal the `mcp.auth` layer validated: `principal.user` (the caller, an `Arc<AuthenticatedUser>`), `principal.scopes`, `principal.token_hash`. **The identity to use under `mcp.auth`.** |
| `AuthenticatedUser` | its HTTP extractor: validates the `Authorization` bearer itself and needs the `Arc<JwtClaimsValidator>` bean — the HTTP JWT path, independent of `mcp.auth`. |
| any app type implementing `FromRequestParts` | the app's own extractor (a header, an extension an app layer inserted — app `add_layer` layers wrap `/mcp`). |
| `Option<T>` | the type's optional extractor: `None` when the caller is absent (e.g. no principal on the request, no `Authorization` header); a present but invalid credential is still the extractor's rejection. |

```rust
#[routes]
impl AccountTools {
    /// Who is calling?
    #[tool]
    async fn whoami(&self, #[inject(identity)] principal: McpPrincipal) -> String {
        format!("{} ({} scopes)", principal.user.sub, principal.scopes.len())
    }
}
```

- **Compile-time check.** A bean-backed identity whose bean is missing
  (`AuthenticatedUser` without `JwtClaimsValidator`) is a compile error at
  `.register_mcp_service::<Svc>()` (``bean `Arc<JwtClaimsValidator>` is not
  present in the application state``), not a failure at the first call.
- **Rejections.** The extractor's `Rejection` becomes an `McpError` by kind:
  `401` → JSON-RPC `unauthorized`, `403` → `forbidden`. A required
  `McpPrincipal` with no principal on the request (no `mcp.auth` configured)
  is `unauthorized` with a message saying so.
- **Order** per call: `#[tool(scopes/any_scopes)]` check → identity → guards
  (`#[roles]`, `#[guard]`) → params → the method.
- **`#[roles]` / guards on `McpPrincipal`.** It implements `Identity` and
  `RoleBasedIdentity` by delegating to `principal.user`, so the shared
  `RolesGuard` and custom guards work unchanged.
- **Under `mcp.auth`, declare `McpPrincipal`, not `AuthenticatedUser`.**
  `AuthenticatedUser` keeps its HTTP extractor (it does not read the `mcp.auth`
  principal), so it compiles only with the `JwtClaimsValidator` bean and
  never sees an opaque-token or Basic caller. Migration:
  `docs/migration/mcp-identity.md`.
- **No request holds two copies of its caller**: `McpPrincipal.user` is an
  `Arc<AuthenticatedUser>` and the layer deposits that same handle as the
  identity extension. The JWT path builds one `AuthenticatedUser` per request;
  on the opaque-token path (`introspection`/`userinfo`) a cache hit builds none
  and reuses the one cached for that token. Extracting an `McpPrincipal` is a
  refcount bump; reads go through `Deref` (`principal.user.sub`), an owned copy
  is `(*principal.user).clone()`.
- **Hand-built calls.** A member that takes the raw `ToolCall` (or
  `ResourceCall`/`PromptCall`) can still look the caller up from the request
  extensions with `call.identity::<T>()` (the shared `Arc<T>` first, then a
  plain `T`) or `call.extension::<McpPrincipal>()`; `#[inject(identity)]` does
  not go through these.

#### Struct-level identity: one caller for the whole endpoint

A parameter identity is per member. When *every* member of a service needs the
caller — an application identity resolved from a session cookie, an API key, a
header the gateway sets — declare it once on the struct, exactly as on an HTTP
controller. `#[inject(identity)]` and `#[inject(request)]` fields on an
MCP service follow the `#[controller]` contract: same field
attributes, same extractors, same `#[anonymous]`-less fail-closed rule, same
`#[request_helper]` methods, and the members read them as `self.<field>`.

```rust
#[controller]
pub struct SurveyTools {
    #[inject] surveys: SurveyService,
    #[inject(identity)] user: AppUser,           // the app's FromRequestParts type
    #[inject(request)] headers: HeaderMap,       // any other request-scoped extractor
}

#[routes]
impl SurveyTools {
    #[tool]
    async fn mine(&self) -> Vec<Survey> {
        self.surveys.owned_by(&self.user.id).await
    }

    #[tool]
    #[roles("admin")]                            // the struct identity's roles
    async fn purge(&self) -> String { self.tag("purged") }

    #[request_helper]
    fn tag(&self, what: &str) -> String {
        format!("{what} by {} ({:?})", self.user.id, self.headers.get("x-request-id"))
    }
}
```

What differs from a parameter identity is *where* the extraction runs, and
that is the point:

- **The endpoint fails closed, as a whole.** The request-scoped fields are
  extracted **once per HTTP request**, in a layer on `/mcp` that runs before
  rmcp parses the body — before `initialize`, before the session is created,
  before any JSON-RPC message is dispatched. A request the extractor rejects
  is answered with the extractor's **HTTP** rejection (a `401` with the
  app's body, not a JSON-RPC error inside a `200`), and no session is opened
  for it. An `Option<T>` identity admits the anonymous request with `None`.
- **Every registered service's scope must pass.** Services sharing the
  endpoint each contribute their scope; all of them run on every request,
  whichever member the message targets. Two services wanting different
  callers on one endpoint is a design to avoid, not a feature: declare the
  identity where it belongs, or use `Option<T>`.
- **CORS preflight is skipped** (`OPTIONS` carries no credentials by design).
- **Members run on the request façade**, like HTTP routes: `self.user` is the
  field, `#[request_helper]` methods see it too, and `Self` in a member body
  names the façade — an associated item of the service is named through the
  service type (`SurveyTools::CONST`), and a member cannot expose `Self` in
  its signature (compile error).
- **Roles and visibility.** `#[roles]`/`#[all_roles]` on a member check the
  struct identity (it must implement `RoleBasedIdentity`; an `Identity` alone
  is a subject without roles, and a plain `FromRequestParts` type is neither,
  so roles on its members never hold). The member lists hide what the caller
  cannot invoke, as under `mcp.auth`.
- **Sessions are bound to the subject.** When the identity has a subject
  (`Identity`), a session opened by one subject is `404 Not Found` for
  another — the same binding `mcp.auth` applies to its principal, never both.
- **With `mcp.auth`**: the auth layer runs first and the struct identity may
  be `McpPrincipal` (the deposited principal, no second validation; sessions
  bound once, by the auth layer). An app identity rejected with a bare `401`
  gets the `WWW-Authenticate` challenge of `mcp.auth` appended, so an OAuth
  client still discovers the authorization server from that rejection.
- **Cost.** One extraction per HTTP request; each member binds its façade from
  the deposited data (a clone of the request-scoped fields — they must be
  `Clone`, checked at `.register_mcp_service::<Svc>()`), plus the usual `Arc`
  clone of the core. A service without request-scoped fields contributes no
  layer and pays nothing.

### REST routes next to `/mcp` (`McpAuthorizer`)

An application that serves a REST API next to the MCP endpoint usually wants
both judged by the same validator and refused with the same response. The
plugin provides the `/mcp` request check itself as a bean, `McpAuthorizer`;
the auth layer on `/mcp` calls the same value, so the two cannot drift.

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
```

`authorize(&HeaderMap) -> Result<McpPrincipal, Response>` runs, in order:

1. the `mcp.allowed-origins` check (only when the request has an `Origin`);
2. the credential read: `Authorization: Bearer …`, or `Basic …` under
   `mcp.auth.basic`;
3. validation through the `McpTokenValidator` bean (a test-pinned validator
   included);
4. the client policy: `enforce-azp` and per-client `allowed-scopes` (the
   returned principal's `scopes` are the capped ones);
5. the server-wide `required-scopes`.

On refusal, the `Err` is the response `/mcp` would have answered: the same
status (401, 403 `insufficient_scope`, 503 when the IdP is unreachable), the
same `WWW-Authenticate` challenge(s) with `resource_metadata` (none on 503),
and the same OAuth JSON body. It is logged like an `/mcp` rejection (target
`r2e_mcp::auth::layer`). `OPTIONS` preflights are the caller's business; the
`/mcp` layer lets them through without calling the check.

Without `mcp.auth`, or with `mcp.enabled: false`, the bean is disabled and
`authorize` fails closed: 503, no challenge. Removing the section never turns a
protected route public. `is_enabled()` tells the two states apart.

### Configuration reference

| key | default | notes |
|---|---|---|
| `issuer` | — (required unless `basic` is set) | must be `https://` unless `allow-insecure: true` |
| `basic.username`, `basic.password` | — | HTTP Basic pair (presence enables the scheme; composes with `issuer`); `username` must not contain `:` |
| `basic.realm`, `basic.roles`, `basic.scopes` | `mcp` / — / — | challenge realm; roles and scopes the Basic principal carries |
| `resource`, `resource-name` | derived | canonical resource URI + display name |
| `discovery` | `eager` (`lazy` under `dev` profile) | `eager` = fetch at boot, fail fast; `lazy` = first use; `off` = explicit endpoints only (requires `jwks-url` / `introspection-endpoint` / `userinfo-endpoint`, per validation mode) |
| `discovery-ttl-secs` | 3600 | metadata cache TTL (stale-if-error) |
| `jwks-url`, `authorization-endpoint`, `token-endpoint`, … | discovered | explicit overrides; each must be an absolute `https://` URL (`http://` only with `allow-insecure`), checked at boot. An empty `jwks-url` (`${MCP_JWKS_URL:}`) means "discovered"; an empty endpoint is a boot error |
| `token-validation` | `jwt` | `jwt` = local JWKS validation (zero network per request); `introspection` = RFC 7662 (opaque tokens; requires `client-id` + `client-secret`); `userinfo` = OIDC userinfo probe (Google-style opaque tokens; forces `audience: skip`) |
| `client-id`, `client-secret` | — | confidential client the introspection backend authenticates as (Basic) |
| `introspection-endpoint`, `userinfo-endpoint` | discovered | explicit overrides for the opaque backends |
| `opaque-cache-ttl-secs` | 60 | positive validation cache for opaque tokens (capped by the token's `exp`; rejections cached 5s, outages never; concurrent misses for one token share one IdP request) |
| `opaque-cache-max-entries` | 1024 | opaque-token cache size cap; least-recently-used live entry evicted at capacity |
| `allowed-algorithms` | RS256, ES256, PS256 | JWT signature algorithms |
| `clock-skew-secs` | 60 | leeway for `exp`/`nbf` |
| `jwks-min-refresh-interval-secs` | 10 | minimum delay between two JWKS re-reads: a token signed by a brand-new key (unknown `kid`) gets a 401 until it elapses after the last read. Set 0 or 1 in key-rotation tests; keep the default in production (it rate-limits re-reads triggered by unknown-`kid` tokens) |
| `audience` | `resource` | `any-of` (+ `extra-audiences`), `client-id`, `skip` |
| `required-scopes` | — | server-wide scope floor (403 below it) |
| `scopes-supported` | `required-scopes` | advertised in the PRM and shim metadata |
| `scope-claim` | `scope`, then `scp` | set `permissions` for Auth0 RBAC; a name or a dotted path, resolved like `roles-claim` |
| `roles-claim` | `roles` + `realm_access.roles` | custom claim REPLACES defaults; a name or a dotted path (`realm_access.roles`, `resource_access.<id>.roles`, `app.authz.groups`) — a top-level claim literally named with the dots wins when present |
| `client-roles-for` | — | merge Keycloak `resource_access.<id>.roles` |
| `public-client-id`, `shim` | — / auto | shim on iff a client is declared; `shim: false` opts out |
| `public-clients` | — | several pre-registered clients, chosen by redirect URIs (`client-id`, `redirect-uri-allowlist`, `scopes`, `allowed-scopes`); exclusive with `public-client-id` |
| `enforce-azp` | `false` | refuse a bearer whose `azp`/`client_id` is not a declared client |
| `registration-path` | `/oauth/register` | mounted under `mcp.path` |
| `redirect-uri-allowlist` | localhost/Claude/Inspector | single-client form only; custom list REPLACES defaults; `:*` = any port, trailing `*` = prefix |
| `extra-authorize-params` | — | map of query params merged into every authorization request (server wins over client duplicates); needs the shim — the mirror rewrites `authorization_endpoint` to `{mcp.path}/oauth/authorize`, which 302-redirects to the IdP |
| `filter-members` | `true` | hide unauthorized tools, resources and prompts from their list methods |
| `allow-insecure` | `false` | permit `http://` issuer/JWKS (dev only) |
| `mcp.allowed-origins` | — | transport-level Origin rejection list (DNS-rebinding guard) |
| `mcp.cors.allowed-origins` | Claude origins (+ localhost under `dev`) | origins granted browser CORS access |

Scope lists (`required-scopes`, `scopes-supported`) take one scope per entry:
an empty entry, or one holding a space, `"`, `\` or a non-printable / non-ASCII
character (RFC 6749 §3.3), fails the boot — `["openid profile"]` must be
written `[openid, profile]`.

### Provider matrix

| | issuer | DCR | audience | scopes / roles |
|---|---|---|---|---|
| **Keycloak** | `{base}/realms/{realm}` | anonymous DCR blocked → **shim** | add an **Audience mapper** (client scope) = the resource URI, else tokens carry `aud: ["account"]` → 401 | `scope`; roles from `realm_access` / `resource_access` (`client-roles-for`) |
| **Auth0** | `https://{tenant}.auth0.com/` (trailing slash!) | optional toggle | API identifier; inject `audience=` via `extra-authorize-params` (or `audience: any-of` + `extra-audiences` if the client sends it) | `scope`, or RBAC `permissions` → `scope-claim: permissions` |
| **Google** | `https://accounts.google.com` | none → **shim** | opaque access tokens → `token-validation: userinfo` (no `aud` binding — `audience: skip` is forced) | n/a |
| **Entra ID** | `…/{tenant}/v2.0` (path-insertion discovery handled) | none → **shim** | app-ID URI → `any-of` | `scp` claim (default ladder covers it); `roles-claim: roles` |
| **Okta** | `https://{org}.okta.com/oauth2/{as}` | gated → shim | `any-of` | `scp` (array form covered) |

### Keycloak walkthrough

1. Create a **public client** `mcp-public` in your realm: Standard flow on,
   PKCE `S256`, no client secret.
2. Redirect URIs on that client: `https://claude.ai/api/mcp/auth_callback`,
   `https://claude.com/api/mcp/auth_callback`, plus
   `http://localhost:*` for the Inspector.
3. Create a **client scope** `mcp` (default) with an **Audience mapper**
   whose included audience is your resource URI (e.g.
   `https://api.example.com/mcp`). Without it Keycloak issues
   `aud: ["account"]` and every token is rejected.
4. Optionally add scopes `mcp:read` / `mcp:write` (optional client scopes)
   and realm roles for `#[roles]`.
5. Configure R2E (the three keys at the top of this section).
6. `curl -i https://api.example.com/mcp` → `401` with
   `WWW-Authenticate: Bearer resource_metadata="…"` — the flow is live.
7. `npx @modelcontextprotocol/inspector`, or add the URL as a Claude custom
   connector: the client discovers the PRM, "registers" through the shim,
   runs authorization-code + PKCE against Keycloak, and calls tools.

To keep loopback redirects off the client hosted agents use, create a second
public client (`mcp-local-cli`: same settings, redirect URIs
`http://localhost:*` and `http://127.0.0.1:*` only, same `mcp` scope so the
audience mapper applies), drop `http://localhost:*` from `mcp-public`, and
declare both under `public-clients` (see "Several public clients").

### Testing authenticated servers (no Docker)

`r2e` feature `mcp-testing` (or `r2e-mcp` feature `testing`):

```rust
use r2e::r2e_mcp::testing::pin_mcp_validator;
use r2e_test::TestJwt;

const RESOURCE: &str = "http://localhost:3000/mcp";
let jwt = TestJwt::for_resource(RESOURCE);      // aud = resource (RFC 8707)
let app = pin_mcp_validator(AppBuilder::new(), &jwt, RESOURCE)  // BEFORE load_config
    .load_config::<()>()
    .plugin(McpServer::new())
    .build_state().await
    .register_mcp_service::<MathTools>();
let token = jwt.token_builder("alice").scopes(&["mcp:write"]).build();
```

With the test client (see [Testing](#testing)) no token is built by hand:
`app.mcp().as_user("alice", &[]).with_scopes(&["mcp:write"]).await`.

The pinned validator (HS256, in-process) replaces the JWKS path via
`override_bean`, and the config overrides set `discovery: off` — **zero
network I/O at boot** while the real auth layer, well-known routes and
per-tool checks stay active. `TokenBuilder` mints every real-world token
shape: `.scopes()`, `.audiences()` (array `aud`), `.realm_roles()` /
`.client_roles()` (Keycloak), `.claim("scp", …)` (Entra/Okta), `.expired()`.
See the authenticated smoke in `examples/example-mcp/tests/mcp_e2e.rs` for
the complete wiring pattern; protocol and auth edge cases live in
`r2e-mcp/tests`.

For a real RS256/JWKS path without Docker, run the embedded `r2e-oidc` plugin
as the issuer: register the MCP client with
`ClientRegistry::add_public_client(...).with_scopes([...])`, configure the
audience to the MCP resource, and the local `/oauth/authorize` +
`/oauth/token` endpoints run Authorization Code + PKCE S256 end to end.
Clients are fail-closed — a client without `with_scopes` can only get an empty
scope, and anything outside its allowlist is rejected with `invalid_scope`.
The token endpoint honors the allowlisted `scope`
and accepts the matching RFC 8707
`resource` indicator (`resource=http://localhost:3000/mcp` → token `aud` =
the configured MCP resource). Any other resource is rejected with
`invalid_target`, so a shared issuer cannot mint tokens for arbitrary APIs. An
issued token then validates against `mcp.auth.issuer:
http://localhost:<port>` end to end. For a same-process issuer, pass
`oidc.claims_validator()` through `McpTokenValidator::jwt(...)` and set MCP
discovery to `off`; a validator override needs no dummy `mcp.auth.jwks-url`.
The explicitly enabled password grant remains available for non-browser
fixtures.

### Testing against a real Keycloak (Docker)

`r2e-devservices` feature `keycloak` ships `DevKeycloak`: a containerized
Keycloak importing a bundled MCP realm (`r2e-mcp`) — public clients
`mcp-public` (PKCE S256, claude.ai redirect URIs) and `mcp-local-cli`
(loopback redirect URIs only) whose default scope `mcp` stamps
`http://localhost:3000/mcp` into the token `aud`, optional scopes
`mcp:read`/`mcp:write`, direct-grant client `test-cli`, confidential
`mcp-introspect` for RFC 7662, and users `alice` (admin) / `bob` (user).

```rust
let kc = DevKeycloak::shared().await;   // one container for the whole suite
let app = secured_plugin_app(McpServer::new().with_auth(McpAuthConfig {
    issuer: kc.issuer(),
    resource: Some("http://localhost:3000/mcp".into()), // = the realm's audience mapper
    allow_insecure: Some(true),
    ..Default::default()
})).await;
let token = kc.password_token("alice", "alice-password", "test-cli", "mcp:read").await;
```

This exercises the whole production path — discovery against the container,
RS256/JWKS, audience binding, scope checks, `tools/list` filtering. See
`r2e-mcp/tests/auth/keycloak.rs` (Docker-gated, `-- --ignored`).
