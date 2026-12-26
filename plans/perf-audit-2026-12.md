# Runtime & Compile-Time Performance Audit (2026-12-26)

Status: **COMPLETE — ALL ITEMS SHIPPED (Waves 1–3, including breaking items)** (`perf/audit-2026-12`).
Release PR (`scripts/bump-version.sh`) to be cut separately; breaking entries are recorded under `## [Unreleased]` in `r2e-core`, `r2e-security`, and `r2e` changelogs.

## Relationship to prior audits

This document builds on — and does not repeat — already-shipped work:

- [`docs/claude/hot-path-clone-audit.md`](../docs/claude/hot-path-clone-audit.md)
  (2026-08-29): eliminated per-request deep clones of immutable config (`BeanState`
  behind one `Arc`, `Arc<MetricsConfig>`, pre-built `jsonwebtoken::Validation`
  per algorithm, `Bytes`-backed OpenAPI/PRM docs, etc.) and added the allocation
  regression guards (`cargo test -p example-app --test hotpath`,
  `cargo test -p r2e-mcp --test hotpath`).
- [`docs/claude/rejection-layout.md`](../docs/claude/rejection-layout.md)
  (2026-10-12): shrunk `Rejection` from 304 B to 56 B (hot-inline + cold-boxed
  `Extras`).
- [`plans/codegen-compile-time-audit-2026-12.md`](./codegen-compile-time-audit-2026-12.md)
  & [`docs/claude/di-compile-time.md`](../docs/claude/di-compile-time.md)
  (2026-12-13..14): 8-slot `ProvisionIndex` + `HasSlot` tuple lookup, shared
  HTTP metadata helpers (P1), and `StateBlock` for controller deps (P2).
- [`docs/research/HANDOFF-perf-tpc.md`](../docs/research/HANDOFF-perf-tpc.md):
  sharded `SO_REUSEPORT` serving, `TCP_NODELAY`, `json-sonic` SIMD codec.

Everything below is **remaining headroom** after those baselines.

---

## Summary Table

### Runtime Opportunities

| ID | Crate | Area | Est. Impact | Effort | Breaking? | Status |
|---|---|---|---|---|---|---|
| **RT-1** | `r2e-core` | `HttpTraceLayer` + `RequestId` per-request allocs & per-poll `Arc::clone` | Medium–High (every HTTP req) | Low–Med | No | **Done** (`cb0221cd`) |
| **RT-2** | `r2e-core` | `GraphKeepAlive` re-boxes every response body | Medium (every HTTP req) | Low | No | **Done** (`24cfd927`) |
| **RT-3** | `r2e-core` | `CatchPanicLayer` (×2): future size (~240 B) & redundant `Arc` clones | Low–Med (every HTTP req) | Low | No | **Done** (`8199418b`) |
| **RT-4** | `r2e-rate-limit` | `InMemoryRateLimiter` & `RateLimiter` allocate key on every hit + `guard.rs` formatting | Medium (rate-limited routes) | Low | No | **Done** (`3d5bfb48`) |
| **RT-5** | `r2e-security` | Optional bounded cache of validated JWTs | **Very High** (auth APIs) | Medium | Yes (`SecurityConfig` `#[non_exhaustive]` + `token_cache`) | **Done** (`0f84f8f4`, `f15863f4`) |
| **RT-6** | `r2e-cache` | `InMemoryStore` boxes a `Future` per lookup & has no capacity bound | Medium (cached routes) | Med | No | **Done** (`b86e5dc8`) |
| **RT-7** | `r2e-http` | Own hyper accept loop (`hyper_util::auto::Builder` tuning) | Medium (high-QPS / H1/H2) | Medium | No | **Done** (`f37f42b2`) |

### Compile-Time Opportunities

| ID | Crate | Area | Est. Impact | Effort | Breaking? | Status |
|---|---|---|---|---|---|---|
| **CT-1** | `r2e-macros` | Split `__r2e_invoke_*` to stop monomorphizing full handler bodies over HList `__R2eS` | **Very High** (incremental + dev/rel) | Med–High | `r2e-macros` patch | **Done** (`ef95477f`) |
| **CT-2** | `r2e-macros` | Check `syn/extra-traits` & feature-gate proc-macro sub-generators (`cron`, gRPC, MCP) | Medium (cold builds) | Low–Med | No (with defaults) | **Done** (`40e6d132`, `2b7d288a`) |
| **CT-3** | `r2e-core` / `r2e` | Trim unconditional deps (`futures-util` outside `ws`; gate `garde`/`serde_yaml`; drop `security` from `r2e` defaults) | Medium (cold builds) | Low–Med | Yes (`r2e-core`, `r2e`) | **Done** (`30cf3232`, `24c509f9`) |
| **CT-4** | `r2e-macros` | Gate `register_meta` / reduce per-param autoref probe expansion | Low–Med (check time) | Medium | No / `r2e-macros` patch | **Done** (`24213d8c`) |
| **CT-5** | `r2e-core` | Hierarchical / wider `ProvisionIndex` (>250 beans, `recursion_limit`) | Medium (large apps >250 beans) | Medium | **Yes** (`ProvisionIndex::Index`) | **Done** (`8582d6cc`) |
| **CT-6** | Workspace | `[profile.dev.package."*"] debug = false` (or `line-tables-only`) | Medium–High (dev link time) | Trivial | No | **Done** (`76bc5424`) |

---

## Part 1 — Runtime Performance Opportunities

### RT-1: `HttpTraceLayer` & `RequestId` hot-path allocations

**Sites:**
- `r2e-core/src/runtime/http_trace.rs` (`HttpTraceService::call`, `HttpTraceResponseFuture::poll`, `RequestContext`)
- `r2e-core/src/runtime/request_id.rs` (`resolve_request_id_from`, `fresh_request_id`)

**Findings:**
1. **Per-request `Arc::new(RequestContext { span, state })`** (`http_trace.rs:627`): allocates a heap `Arc` on every traced request, even when `state` is `None` (the default `DefaultRequestSpan`).
2. **Per-poll `Arc::clone(&traced.context)`** (`http_trace.rs:664`): `REQUEST_CONTEXT.sync_scope(Arc::clone(&traced.context), || inner.poll(cx))` bumps and drops the atomic refcount on *every single poll* of the handler future.
3. **Unconditional `RequestSpan` extension insertion** (`http_trace.rs:611`): inserts `RequestSpan(span.clone())` into `req.extensions_mut()` on every traced request (`Box<dyn Any>` allocation inside `http::Extensions`), even though `with_request()` already exposes the span via task-local and most handlers never extract `RequestSpan`.
4. **Duplicate `MatchedPath` lookup** (`http_trace.rs:566` and `http_trace.rs:603`): `req.extensions().get::<MatchedPath>()` is queried twice in `call()`.
5. **`RequestId` multi-allocation** (`request_id.rs:14-45`): `fresh_request_id()` allocates a `String` (`encoded.to_owned()`) and a `HeaderValue` (`Bytes` alloc), then `resolve_request_id_from` does `id.clone()` (second `String` alloc) for `RequestId(id.clone())` and `header.clone()` for request/response headers.

**Proposed fixes:**
- Eliminate the duplicate `MatchedPath` lookup immediately (keep `matched_path` / `label` from step 1).
- For `RequestId`: build the UUID once into `Bytes` (36 bytes), derive `HeaderValue::from_maybe_shared(bytes.clone())` (zero copy), and store `Arc<str>` or `Bytes` internally (or avoid the extra `id.clone()` when `resolve_request_id` can pass `&str` from the `HeaderValue` directly to `make_span` and only allocate `RequestId` once).
- For `RequestContext` in `HttpTraceResponseFuture`: store `span` and `state` inline in `Traced<M>` (no `Arc::new` per request) and use a thread-local scoped pointer (or `scoped_tls`-style guard active only during the synchronous `poll()` call, which cannot escape because `with_request` takes a synchronous closure `FnOnce(&Span, Option<&SpanState>) -> R` and never hands out the `Arc`). That removes both the per-request `Arc::new` and the per-poll `Arc::clone`/atomic drop!
  - *Invariant to preserve:* `with_request` / `with_request_state` must remain panic-safe (RAII drop guard restores previous pointer on unwind) and strictly scoped to the `poll()` duration.
- For `RequestSpan` extension: evaluate making `FromRequestParts` for `RequestSpan` read from `with_request(|s, _| RequestSpan(s.clone()))` first (with fallback to `parts.extensions`), removing the unconditional `req.extensions_mut().insert(RequestSpan(...))` on every traced request while keeping `RequestSpan` extraction working identically inside `HttpTraceLayer`.

**Verification:**
- `cargo test -p r2e-core --test runtime` (http_trace & request_id tests)
- `cargo test -p example-app --test hotpath -- --nocapture` (expect drop in per-request alloc count)
- `cargo test -p example-app --test serve_observability`

---

### RT-2: `GraphKeepAlive` re-boxes every response body

**Site:** `r2e-core/src/runtime/layers.rs:139-141`

**Finding:**
`GraphKeepAliveFuture::poll` wraps every response body unconditionally:
```rust
Poll::Ready(Ok(response.map(move |body| {
    crate::http::Body::new(GraphBody { inner: body, graph })
})))
```
`Body::new(...)` heap-allocates (`Box::pin`) and adds a second dynamic-dispatch layer (`Body(GraphBody(Body(...)))`) on *every* HTTP response — including fixed, already-materialized in-memory bodies (`Json`, `String`, `Bytes`, `Empty`, error responses) whose data is already buffered and which cannot invoke any bean or `GraphHandle` during body streaming.

**Proposed fix:**
- Check `body.is_end_stream()` (or inspect `r2e-http`'s `Body` to detect already-materialized `Full`/`Empty` bodies, e.g. `body.is_in_memory()` / `try_into_bytes` helper in `r2e-http`).
- When the body is already completely materialized (not a stream), return the `Response` directly without wrapping in `GraphBody` — dropping `graph` once the handler future has completed.
- Keep `GraphBody` for streaming bodies (SSE, chunked streams, proxied bodies) so the ownership guarantee ("the bean graph outlives every streaming response body") holds strictly.

**Verification:**
- `r2e-core` lifecycle / graph-drop tests (especially streaming body + `oneshot` tests)
- `cargo test -p example-app --test hotpath -- --nocapture`

---

### RT-3: `CatchPanicLayer` (installed twice): future size & redundant clones

**Site:** `r2e-core/src/runtime/panic.rs:80-176`

**Finding:**
`CatchPanicLayer` is installed at two slots (innermost + outermost). Per request, each layer:
- clones `MatchedPath` (`Arc`), `hook` (`Option<Arc>`), and `projector` (`ErrorProjector` = `Arc<dyn Fn>` + `ErrorSchemaInfo`);
- embeds `response: Option<Response>` (~128 B) inline inside `CatchPanicFuture` purely for the cold synchronous-unwind-in-`call` case, inflating the combined handler future by ~240 B across both layers.

**Proposed fix:**
- Bundle `hook` and `projector` into a single `Arc<CatchPanicConfig>` shared by the layer/service/future (1 atomic refcount bump instead of 2–3).
- Change `CatchPanicFuture::response` to `Option<Box<Response>>` (cold path only — zero cost on normal requests, saves ~120 B × 2 on every future allocation).

**Verification:**
- `cargo test -p r2e-core --test runtime panic::`
- `std::mem::size_of::<CatchPanicFuture<...>>()` assertion if desired.

---

### RT-4: Rate-limit hot-path allocations

**Sites:**
- `r2e-rate-limit/src/lib.rs:116-123` (`RateLimiter::try_acquire`)
- `r2e-rate-limit/src/lib.rs:197-208` (`InMemoryRateLimiter::try_acquire`)
- `r2e-rate-limit/src/guard.rs:65-85, 529, 588` (deferred from `hot-path-clone-audit.md`)

**Finding:**
- `InMemoryRateLimiter::try_acquire(&self, key: &str, ...)` calls `self.buckets.entry(key.to_string())` on **every request**, allocating a `String` even when the bucket already exists (99.9% of calls).
- Same in `RateLimiter<K>::try_acquire(&self, key: &K)`: `self.buckets.entry(key.clone())` clones `K` on every call.
- `guard.rs` formats `"{controller}:{method}"` and `ip.to_string()` into intermediate `String`s on every check.

**Proposed fix:**
- Fast-path read/mutate without allocating:
  ```rust
  if let Some(mut bucket) = self.buckets.get_mut(key) {
      // update & refill in place — zero allocation
  } else {
      // slow path: insert via entry(key.to_string())
  }
  ```
  (Same pattern for `RateLimiter<K>` using `self.buckets.get_mut(key)`.)
- In `guard.rs`: format the composite bucket key directly into a single stack buffer (`std::fmt::Write` on a small stack buffer, fallback to `String` only if huge) or single `String::with_capacity` without intermediate `ip.to_string()`.

**Verification:**
- `cargo test -p r2e-rate-limit`

---

### RT-5: Optional bounded cache for validated JWTs

**Site:** `r2e-security/src/jwt.rs:168-180` (also noted in `docs/research/HANDOFF-perf-tpc.md`)

**Finding:**
Every authenticated request runs full asymmetric signature verification (RS256/ES256/etc.) and JSON claims deserialization. Under high QPS with repeated bearer tokens (typical API / SPA / microservice traffic), RSA-2048 verification (~50–150 µs) dominates total request CPU time.

**Proposed fix:**
- Add an **opt-in** bounded validated-token cache on `JwtClaimsValidator` / `SecurityConfig` (e.g., `security.jwt.token-cache-ttl` / `security.jwt.token-cache-max-entries`, default disabled so security semantics are unchanged unless opted in).
- Key: SHA-256 digest `[u8; 32]` of the raw token string (never store raw tokens in memory as keys).
- Value: `Arc<StandardClaims>` + effective expiry `min(token_exp, now + cache_ttl)`.
- Bounded capacity + lazy/periodic eviction to prevent memory exhaustion under token-spray attacks.
- Cache only `StandardClaims` (or `validate()`), checking `now < effective_exp` on every hit.

**Verification:**
- Unit/integration tests in `r2e-security/tests/` covering hit, expiry respected (`exp < cache_ttl`), capacity bound, and invalid/tampered tokens never cached.

---

### RT-6: `r2e-cache` `InMemoryStore` boxing & unbounded growth

**Site:** `r2e-cache/src/lib.rs:120-217`

**Finding:**
- `CacheStore` methods return `Pin<Box<dyn Future<...> + Send + 'a>>`, so `InMemoryStore` heap-allocates a boxed future on every `get`/`set`/`remove` even though it is a synchronous `DashMap` lookup.
- `InMemoryStore` has no `max_entries` bound or eviction policy (expired entries stay until read or cleared).

**Proposed fix:**
- Add an optional `max_entries` cap + eviction strategy (or optional `moka` backend feature, as noted in `HANDOFF-perf-tpc.md`).
- Evaluate whether `CacheStore` can keep object-safety without boxing on sync hits (e.g. a `try_get_sync` fast-path default method returning `Option<Option<Bytes>>` on `CacheStore`, implemented by `InMemoryStore`, called by `Cache` interceptor before falling back to `.get().await`). That is **non-breaking** (default returns `None`) and eliminates the `Box<Future>` allocation on every in-memory cache hit!

**Verification:**
- `cargo test -p r2e-cache -p r2e-utils`

---

### RT-7: HTTP server tuning (`hyper_util::auto::Builder`)

**Site:** `r2e-http/src/server.rs:84-108` (tracked in `docs/claude/roadmap.md` § W11)

**Finding:**
`r2e_http::server::serve` delegates to `axum::serve`, which hides `hyper_util::server::conn::auto::Builder` knobs (`http1_pipeline_flush`, `http1_header_read_timeout`, `http2_adaptive_window`, `http2_max_concurrent_streams`, keep-alive tuning).

**Proposed fix:**
- Own the accept loop inside `r2e-http/src/server.rs` using `hyper_util::server::conn::auto::Builder` + `hyper_util::server::graceful::GracefulShutdown` (preserving `ConnectInfo<SocketAddr>`, `TCP_NODELAY`, and graceful drain semantics).
- Expose high-value knobs on `ServeOptions` with sensible defaults.

**Verification:**
- All `r2e-http` tests + `examples/example-app` serve tests + `examples/example-sharded-bench`.

---

## Part 2 — Compile-Time Performance Opportunities

### CT-1: De-monomorphize generated handler bodies from HList state `__R2eS`

**Sites:**
- `r2e-macros/src/codegen/handlers/emit.rs:140-170`
- `r2e-macros/src/codegen/handlers/pipeline.rs`
- `r2e-macros/src/codegen/controller_impl/mod.rs:130-145`

**Finding:**
Every generated route entry function has the signature:
```rust
async fn __r2e_invoke_Ctrl_method<__R2eS, __R2eMd, ...>(
    __state: __R2eS,
    __req: Request,
    /* deco sets */,
    __core: Arc<Ctrl>,
) -> Response
```
where `__R2eS` is the application's full `BeanState<HCons<B1, HCons<B2, ...>>>` type (dozens to hundreds of nested types).
Consequences:
1. The **entire** async state machine for every route (guards, parameter extraction, validation, interceptors, user handler call, `IntoResponse`) is monomorphized with a massive mangled symbol containing the whole HList.
2. **Severe incremental rebuild penalty**: adding, removing, or reordering a single bean in `main.rs` changes `__R2eS`, forcing rustc/LLVM to re-monomorphize and re-codegen **every route of every controller** in the binary.

**Proposed fix:**
Split each generated handler into two parts:
1. **Thin generic shell** (only generic over `__R2eS`, `__R2eMd`, `__R2eMp`): extracts what actually touches `&__state` (`RequestData::extract`, `FromRequestPartsVia` for param identity, `ManagedResource::acquire`, `ErrorProjector` lookup if needed).
2. **Non-generic inner function** (`async fn __r2e_exec_Ctrl_method(__ctrl: ..., __parts, __body, /* deco sets */) -> Response`): runs guards, non-state extractors (`Path`, `Query`, `Json`, etc.), validation, interceptors, the user method call, and `IntoResponse`.
   - For routes with no request-scoped DI fields, no param identity, and no `#[managed]` params (and a known error projector or `HttpError` fallback), almost nothing remains in the generic shell.
   - Note: `FromRequestParts<S>` extractors like `Path`/`Query`/`Json` don't actually use `S`; calling them with `&()` inside the non-generic function avoids monomorphizing `Json::from_request` / `Path::from_request_parts` over `BeanState<HCons<...>>`! (Only custom user extractors that require `S` would need care — check whether any built-in/user extractors require `S` or if we can keep `FromRequestParts<()>` for known standard extractors / `#[anonymous]` paths.)

**Constraint:** Preserve exact `cargo expand` invariants from `docs/claude/controller-identity-codegen-refactor.md` (single `Arc` clone, zero extra boxing, exact error projection).

**Verification:**
- `cargo test -p r2e-core --test controller`
- `cargo test -p r2e-compile-tests`
- Incremental rebuild timing: touch one `.provide(...)` in a 50-controller app and compare `cargo build` wall time before/after.

---

### CT-2: Trim `r2e-macros` compile cost (`syn/extra-traits` & feature gates)

**Sites:**
- `Cargo.toml:204` (`syn = { version = "2", features = ["full", "extra-traits", "visit", "visit-mut"] }`)
- `r2e-macros/Cargo.toml`

**Findings:**
1. **`syn` with `extra-traits`** generates `Debug`, `Eq`, `PartialEq`, `Hash` for every `syn` AST node, noticeably increasing `syn`'s compile time on cold builds. Audit whether `r2e-macros` actually relies on `syn`'s `extra-traits` (or only on `visit`/`visit-mut`/`full`).
2. **`r2e-macros` is monolithic**: it unconditionally compiles `cron` (even when `scheduler` is off) and all gRPC/MCP/multipart/scheduler/bg-service codegen modules even for minimal HTTP apps.

**Proposed fix:**
- Test removing `extra-traits` from `syn` in workspace `Cargo.toml` (and add it only to crates that genuinely need it, if any).
- Consider optional Cargo features on `r2e-macros` (`scheduler` -> `dep:cron`, `grpc`, `mcp`, `multipart`) forwarded by `r2e` / `r2e-scheduler` / `r2e-grpc` / `r2e-mcp` (defaulting to enabled or forwarded transparently so no user breaks).

**Verification:**
- `cargo check --workspace --all-targets`
- `cargo check -p r2e-featureless-tests`

---

### CT-3: Trim unconditional dependencies in `r2e-core` and default `r2e` features

**Sites:**
- `r2e-core/Cargo.toml:28-55`
- `r2e/Cargo.toml:22`

**Findings:**
1. **`futures-util` in `r2e-core`** is always compiled even when the `ws` feature is disabled, solely because of two tiny call sites outside `ws/`:
   - `r2e-core/src/error/rejection.rs:323` (`futures_util::FutureExt::now_or_never` — replaceable with a 4-line `Waker::noop()` poll using std 1.85+!).
   - `r2e-core/src/web/sse.rs:565` (check if test/doc-only or easily written with `futures_core::Stream`).
   Moving `futures-util` behind `ws` removes a large proc-macro + crate subtree from non-WS builds.
2. **Other unconditional `r2e-core` deps** (for future minor / feature review):
   - `garde` (with `derive` + `email` feature) is always compiled even when an app doesn't use validation.
   - `serde_yaml` (deprecated, compiles C `unsafe-libyaml`) is always compiled.
3. **`r2e` default features**: `default = ["security", "events", "utils"]` pulls `jsonwebtoken` + `aws-lc-rs` (9.23 s C/asm build script in `codegen-compile-time-audit-2026-12.md`) + `reqwest` on every default `r2e` build. Changing `default` would be **breaking**, so only consider for a major/minor milestone (or document `default-features = false` prominently for services without JWT).

**Verification:**
- `cargo check -p r2e-core` (default features) and `cargo check -p r2e-core --features ws`
- `cargo tree -p r2e-core` before/after.

---

### CT-4: Reduce macro expansion volume in `#[routes]`

**Sites:**
- `r2e-macros/src/codegen/handlers/pipeline.rs`
- `r2e-macros/src/codegen/controller_impl/mod.rs`

**Findings:**
- Every extracted parameter emits `ToRejection` + `__maybe_validate` autoref probe blocks, and every route emits `ProjectionProbe` + (when applicable) `IdentityReuse` probes.
- `register_meta` builds `Vec<RouteInfo>` + OpenAPI schema probes even when the consumer does not enable `openapi`.

**Proposed fix:**
- Consolidate repetitive per-param extraction/rejection/validation boilerplate into tiny generic helper functions in `r2e_core::web::extract` (similar to what P1 did for `r2e_core::meta::codegen`), reducing token count and per-site trait-solving work.
- Keep `register_meta` lightweight (already improved by P1 in `codegen-compile-time-audit-2026-12.md`).

**Verification:**
- `cargo test -p r2e-compile-tests`
- Downstream `cargo check` timings on 100-controller / 100-route synthetic crates.

---

### CT-5: Hierarchical / wider `ProvisionIndex` for very large apps (>250 beans)

**Sites:**
- `r2e-core/src/type_list/provision_index.rs`
- `docs/claude/di-compile-time.md`

**Finding:**
With 8-slot `Block` + `HasSlot`, check time is linear in `N/8` blocks (~1.5 s at 250×10, ~3.9 s at 500×5), and `#![recursion_limit = "512"]` is still needed above ~110 beans.

**Proposed fix (breaking — schedule only with a planned `r2e-core` minor bump):**
- Either widen to 16-slot blocks (already measured at 3.43 s for 500×5 in `codegen-compile-time-audit-2026-12.md`), or move to a 2-level / tree index (`O(log N)` solver depth) which also removes the `recursion_limit` ceiling.

---

### CT-6: Workspace dev link-time optimization

**Site:** `Cargo.toml:244-261`

**Finding:**
In `[profile.dev]`, all third-party crates (`aws-lc-rs`, `sqlx`, `tonic`, `rmcp`, `axum`, `syn`, etc.) emit full DWARF debuginfo, inflating `target/` and slowing down every dev/test link.

**Proposed fix:**
Add to root `Cargo.toml`:
```toml
[profile.dev.package."*"]
debug = false
```
(Or `debug = "line-tables-only"` to keep file:line in dependency backtraces while still cutting debuginfo size dramatically. Workspace members keep full debuginfo.)

**Verification:**
- `cargo test --workspace` compiles & links cleanly; backtraces on panics in workspace code stay intact.

---

## Recommended Execution Waves

1. **Wave 1 — Quick wins, zero breaking changes** ✅ **DONE**
   - [x] **RT-4** (`3d5bfb48`): `InMemoryRateLimiter` / `RateLimiter` `get_mut` fast-path + stack-buffered `KeyBuf` in `guard.rs`
   - [x] **RT-3** (`8199418b`): `CatchPanicFuture` shared `Arc<CatchPanicConfig>` + `Option<Box<Response>>` (`built router with owning beans`: 3603 B → 2803 B, **-800 B/req**)
   - [x] **RT-1** (`cb0221cd`): `HttpTraceLayer` single borrowed `MatchedPath` lookup, `RequestId` `Bytes` / `HeaderValue::from_maybe_shared`, panic-safe scoped TLS `RequestContextGuard` (no per-request `Arc::new` or per-poll `Arc::clone`), and lazy `RequestSpan` extraction via `with_request` (`composed stack`: 35 allocs / 3843 B → **32 allocs / 3743 B**, **-3 allocs / -100 B/req**)
   - [x] **CT-3 (part 1)** (`30cf3232`): Gate `futures-util` behind `r2e-core/ws` (`Waker::noop()` in `rejection.rs`, `UntilShutdown` stream in `sse.rs`; drops `futures-macro` from default `r2e-core`)
   - [x] **CT-2 (part 1)** (`40e6d132`): Dropped unused `syn/extra-traits` from workspace `Cargo.toml`
   - [x] **CT-6** (`76bc5424`): Added `[profile.dev.package."*"] debug = false` in root `Cargo.toml` (no workspace test depends on dependency backtrace line numbers)

2. **Wave 2 — High-impact non-breaking refactors** ✅ **DONE**
   - [x] **RT-2** (`24cfd927`): `GraphKeepAliveFuture` bypasses `GraphBody` re-boxing when `is_end_stream()` or `size_hint().exact().is_some()`, preserving `GraphBody` for streaming bodies (`built router with owning beans`: 27 allocs / 2803 B → **26 allocs / 2779 B**)
   - [x] **RT-5** (`0f84f8f4`, `f15863f4`): Opt-in bounded validated-JWT cache (`TokenCacheConfig`, `JwtClaimsValidator::with_token_cache` / `validate_shared` / `clear_token_cache`), wired into `SecurityConfig` (`#[non_exhaustive]` + `token_cache` + `with_token_cache_from_config` reading `security.jwt.token-cache-ttl` / `token-cache-max-entries`), SHA-256 keys, `min(exp + leeway, now + ttl)` expiry clamping, bounded eviction
   - [x] **RT-6** (`b86e5dc8`): Non-breaking sync fast paths (`try_get_sync` / `try_set_sync` / `try_remove_sync` / `try_remove_by_prefix_sync`) on `CacheStore` wired into `r2e-utils` `Cache`/`CacheInvalidate` interceptors + optional `with_max_entries` / `shared_with_max_entries` on `InMemoryStore` (`CacheInvalidate::group`: 1 alloc / 32 B → **0 allocs / 0 B**)
   - [x] **CT-1** (`ef95477f`): Split `__r2e_invoke_*` into thin state-generic shell + non-generic `__r2e_pre_*` / `__r2e_guards_*` / `__r2e_exec_*` helpers, plus 2/3-tier autoref stateless extraction probes (`ExtractPartsProbe` / `ExtractBodyProbe` -> `()`) in `r2e-core::web::extract`

3. **Wave 3 — Deeper / breaking / optional** ✅ **DONE**
   - [x] **RT-7** (`f37f42b2`): Own hyper accept loop in `r2e-http/src/server.rs` using `hyper_util::server::conn::auto::Builder` (built once per server), `GracefulShutdown`, `ConnectInfoService`, `serve_connection_with_upgrades`, `enable_connect_protocol`, transient accept backoff, and HTTP/1 & HTTP/2 knobs on `ServeOptions`; retired `axum::serve` boundary (`src-baseline-axum-serve.txt`: 4 → 0)
   - [x] **CT-2 (part 2)** (`2b7d288a`): Added optional `scheduler` (`dep:cron`), `grpc`, `mcp`, `multipart` features to `r2e-macros` (all in `default`), `default-features = false` in consumers (`r2e-core`, `r2e`, `r2e-executor`, `r2e-openapi`) with feature forwarding from `r2e-scheduler` / `r2e-grpc` / `r2e-mcp` / `r2e` (`cron` removed from default `r2e` dep tree)
   - [x] **CT-4** (`24213d8c`): Factored shared pipeline helpers in `r2e-core::web::extract` (`__pipeline_traits`, `split_request`, `extract_raw_path_params`, `check_pre_guard`, `check_guard`), hoisted single `use __pipeline_traits::*` per generated fn, and collapsed per-route `ProjectionProbe` emission from 5–12× to 1× via `?` error propagation into a single tail projection
   - [x] **CT-5** (`8582d6cc`, breaking): Two-tier 16×8 `ProvisionIndex` (128-slot `SuperBlock` over 16-slot `Block` for `TCons`, 16-slot `StateBlock` for `HCons`) + 16-stride unrolling of `BuildHList`, `AllGroupsSatisfied`, and `BeanLookup` (`bench-di-check.py`: `250×5` 1.90s → **1.34s** [-29%], `500×5` 6.84s → **3.73s** [-45%], `500×10` 8.63s → **5.18s** [-40%])
   - [x] **CT-3 (parts 2 & 3)** (`24c509f9`, breaking): Gated `garde` behind `validation` and `serde_yaml` behind `yaml` in `r2e-core` (`default = ["validation", "yaml"]`); dropped `security` from `r2e` defaults (`default = ["yaml", "validation", "events", "utils"]`) — default `r2e` no longer pulls `jsonwebtoken`/`aws-lc-rs`/`reqwest`, and `r2e --no-default-features` also drops `garde` and `serde_yaml`/`unsafe-libyaml`
