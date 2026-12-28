# Feature 20 — Proxy & Catch-All Routes

## TL;DR

Express proxy / gateway / multiplexer traffic as first-class controller routes — with DI, guards, interceptors, config, and TestApp support — instead of a hand-written axum fallback. `#[any("/path/{*wildcard}")]` matches every HTTP method for prefix-scoped proxying; `#[fallback]` registers a controller-scoped, app-wide catch-all for requests no other route matched. Any handler can take `r2e::http::extract::Request` as its **last** param for raw method / URI / headers and the streaming body.


## Objective

Make proxy-shaped traffic (registry proxies, API gateways, protocol multiplexers) expressible as **first-class controller routes** — with DI, guards, interceptors, config, and TestApp support — instead of a hand-written axum fallback mounted through `with_layer_fn` with a closure-captured state clone.

Two route kinds plus raw-request access:

- **`#[any("/path")]`** — matches every HTTP method (`r2e::http::routing::any`); combine with a `{*wildcard}` path segment for prefix-scoped proxying.
- **`#[fallback]`** — controller-scoped catch-all registered as the app-wide `Routes::fallback`: handles every request no other route matched, for any method.
- **Raw `Request` parameter** — any route handler can take `r2e::http::extract::Request` as its **last** parameter for full access to method, URI, headers, and the streaming body.

## `#[any]` — all-methods wildcard routes

```rust
use r2e::http::extract::Request;
use r2e::http::response::Response;
use r2e::http::Body;
use r2e::prelude::*;

#[controller]
pub struct ProxyController {
    #[inject]
    upstream: UpstreamClient,
}

#[routes]
impl ProxyController {
    #[any("/registry/{*path}")]
    async fn proxy(&self, req: Request) -> Response {
        // Route on req.method() / req.uri() / req.headers(),
        // stream req.into_body() wherever it needs to go.
        self.upstream.forward(req).await
    }
}
```

- The wildcard segment requires at least one path segment: `/registry/{*path}` matches `/registry/a/b` but not `/registry` or `/registry/`.
- Guards, interceptors, `#[inject]`/`#[config]`, identity params, `#[middleware]`/`#[layer]` all work exactly as on verb routes.
- `#[roles]` works too, but per-protocol auth (e.g. Docker's `WWW-Authenticate` challenge dance) usually belongs in the handler body.

## `#[fallback]` — the app-wide catch-all

```rust
#[routes]
impl ProxyController {
    #[fallback]
    async fn dispatch(&self, req: Request) -> Response {
        // Content-type / path-prefix protocol dispatch, custom 404s, ...
    }
}
```

Rules (all compile errors when violated):

- takes **no path argument** — it matches whatever no other route matched;
- at most **one** `#[fallback]` per controller;
- only on controllers **without a path prefix** (`#[controller]` with no `path`, or `path = "/"`) — the fallback is app-wide, a prefix would be misleading;
- cannot be combined with a verb attribute (`#[get]`, `#[any]`, ...);
- `#[pre_guard]`, `#[middleware]`, and `#[layer]` are not supported (they attach to a `.route(...)` registration; `Routes::fallback` takes a bare handler) — `#[guard]` and `#[intercept]` run inside the handler and work as usual.

Runtime constraints:

- An application has **one** fallback. A second one — another controller `#[fallback]`, or a hand-written router with `.fallback(..)` passed to `merge_router` / `register_routes` — panics at its registration with a message naming both (`two router fallbacks: the `#[fallback]` route of controller `…` and the router registered at src/main.rs:42:10 …`).
- **Declared routes always win.** A path that matches with the wrong method returns **405**, not the fallback (correct HTTP semantics).
- **NormalizePath composes**: with the `NormalizePath` plugin enabled, the trailing slash is stripped by a pre-routing URI rewrite; the trimmed request is routed once, and if it matches nothing it lands in the controller fallback. Note the rewrite also collapses a leading run of slashes (`//x` → `/x`), so a gateway fallback forwards the normalized path, not the raw one.

## Raw `Request` and streaming responses

Handler parameters are passed to axum verbatim, so `Request` (which consumes the body) must be the **last** parameter. Responses stream through plain `IntoResponse` values:

```rust
// Pass-through: reuse the incoming body as the response body (zero buffering)
Response::builder().status(200).body(Body::new(req.into_body())).unwrap()

// Generated stream
Body::from_stream(some_try_stream_of_bytes)

// Redirect to a presigned URL
Redirect::temporary(&url).into_response()
```

## OpenAPI

`#[any]` routes, `#[fallback]` routes, and any route with a `{*wildcard}` path are **excluded from the OpenAPI spec**: they have no single documentable method/shape, and `{*path}` is not a valid OpenAPI path template.

## The escape-hatch ladder

Reach for the first rung that fits; each step down trades framework integration for control:

1. **`#[any]` / `#[fallback]` controller routes** — full DI, guards, interceptors, TestApp. This is the right level for proxies and gateways.
2. **`merge_router(router)` / `register_routes(router)`** — merge a raw `Routes<T>` fragment before state application: raw routes share the app state and global plugins (CORS, tracing, error handling) but get no controller DI, guards, or interceptors. Fragments are **merged, not mounted**: a `.fallback(..)` on the fragment becomes the fallback of the whole application — it answers every unmatched request, replaces the framework 404, and so takes those responses out of the error envelope installed with `error_projection::<E>()` (R2E logs a warning at boot when both are present). To keep a fallback local to the fragment, nest it under a prefix first: `merge_router(Routes::new().nest("/legacy", legacy))` — requests outside `/legacy` then keep the framework 404.
3. **`with_layer_fn(|router| ...)`** — transform the final state-erased `Routes` (add tower layers, nest sub-apps). Runs **after** `with_state`, so the `State` extractor is unusable inside — capture what you need in the closure. It runs in the default `LayerSlot::App` band. Routes the closure adds (`routes.nest(..)`, `routes.merge(..)`) are therefore wrapped by the four outer bands: trace, metrics, CORS and **auth gates**. They are not wrapped by the `App` layers registered before the closure. Use `with_layer_fn_in(LayerSlot::X, ..)` (or `with_layer_in` for a plain layer) when the position matters. See [HTTP stack § Layer bands](./26-http-stack.md).
   Two needs that look like rung 3 belong higher up:
   - **a gate around a group of routes** (an admin console, an embedded frontend under a prefix): that is rung 1 — a controller with the prefix and a `#[guard(..)]` on its impl; an embedded frontend is served from it through the `StaticFiles<E>` bean (`r2e-static`), see [Static files § Behind a guard](../book/src/advanced/static-files.md#behind-a-guard-serving-from-a-controller);
   - **an app-wide middleware that needs a bean** (settings, a pool): a `Plugin` with the bean in `Deps` and `ctx.add_layer_in(LayerSlot::Auth, |routes| routes.middleware_fn_with_state(bean, f))` — no state built by hand before `build_state()`, no `OnceLock`. See `r2e-core/tests/http/layer_slots.rs` (`RefuseWrites`).
4. **`r2e::http::axum_compat`** — the raw axum API, for what `r2e::http` does not re-export (a tower layer with axum-typed bounds, `axum::debug_handler`, a third-party crate spelled in axum types). This rung is **outside R2E's public promise** ("R2E types under `r2e::http`") and is deliberately greppable; prefer asking for a re-export from `r2e::http`. See `plans/runtime-http-dependency-containment.md` §5.3d.

### Merged routes are not in the route metadata

Route metadata — `RouteInfo`, read with `with_meta_consumer::<RouteInfo, _>`,
which is also what the OpenAPI document is built from — is emitted by
`#[routes]`. It lists controller routes (`#[sse]` and `#[ws]` included, as
`GET`) and **nothing from rungs 2 to 4**: a fragment passed to `merge_router`
/ `register_routes`, or added inside `with_layer_fn`, is an opaque router.
The backend router does not expose its route table, so R2E cannot enumerate
it after the fact, and it does not guess. There is consequently no listing of
the *final* router.

When migrating an axum application route by route, do not use the metadata to
check that nothing vanished: keep the expected `(method, path)` list in the
test and send one request per entry through `TestApp`, asserting the status
is neither `404` nor `405`. That exercises the router that is actually
served, merged fragments included. (It runs the handlers, and it cannot tell
a missing route from a matched one once an app-wide `#[fallback]` or a
catch-all `{*path}` answers everything: check those apps against the
fallback's own response instead.)

## Testing

Everything works through `TestApp` / `oneshot` as usual:

```rust
#[r2e::test(app = my_app::MyApp)]
async fn fallback_catches_unmatched(app: TestApp) {
    let resp = app.get("/definitely/not/a/route").send().await;
    resp.assert_status(StatusCode::NOT_FOUND);
}
```

See `r2e-core/tests/proxy_routes.rs` (machinery), `examples/example-app/src/controllers/proxy_controller.rs` + `tests/proxy_test.rs` (App usage), and `r2e-compile-tests/compile-fail/fallback_*.rs` (diagnostics).
