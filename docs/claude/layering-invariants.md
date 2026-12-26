# Layering Invariants (`r2e-core` & `r2e-macros`)

Intra-crate module dependency rules for `r2e-core` and `r2e-macros`. Inter-crate
boundaries (`axum`, `tower-http`, `tokio`, `serde_json`) live in
`docs/claude/architecture.md` and are enforced by `scripts/check-dep-boundary.sh`
and `scripts/check-source-boundary.sh`. This document defines the **internal
layer DAG** inside the two core crates, enforced by `scripts/check-layering.py`.

## Golden Rule

> **Every module in `r2e-core` and `r2e-macros` belongs to a numbered layer
> `L0..=L5`. Real Rust code (outside comments and string literals) in layer
> `Li` may only reference modules in layers `Lj` with `j < i` (or its own
> subtree), plus the explicit intra-layer allowances tabulated below. Zero
> cycles.**

When adding a feature, place each piece in the lowest layer whose dependencies
it actually needs — never take a shortcut import upward from a lower layer.
Existing public paths are preserved via `pub use` re-exports in `lib.rs` or
module facades (non-breaking).

### File Size & Cohesion Guideline

Layering prevents wrong dependency *directions*; within a layer, keep one
clear responsibility per file and split files into a module directory once they
grow past ~500–600 LOC of logic.

---

## 1. `r2e-macros` Layer DAG

| Layer | Modules | Responsibility | Allowed `crate::` deps |
|---|---|---|---|
| **L0** | `util` | Pure AST / token / string / crate-path / OpenAPI-type helpers (`type_utils`, `crate_path`, `hash_tokens`, `runtime_args`, `self_method`) | *(none)* |
| **L1** | `model` | Pure AST data structures & field/param resolution (`types`, `route`, `type_list_gen`, `field_resolver`, `MemberDef`, `WsLimit`) | `L0` |
| **L2** | `extract` | Single-attribute parsers (`route`, `consumer`, `scheduled`, `async_exec`, `managed`, `duration`, `plugins`, `lifecycle`) | `L0..=L1` |
| **L3** | `parsing` | Struct & impl-block parsers (`controller_parsing`, `routes_parsing`, `mcp_routes_parsing`, `grpc_routes_parsing`, `member`, `identity_param`) | `L0..=L2` |
| **L4** | `codegen`, `mcp_codegen`, `grpc_codegen` | Code emitters. `mcp_codegen` and `grpc_codegen` may import shared primitives from `codegen` (never the reverse, never each other) | `L0..=L3` (+ `codegen` for `mcp_codegen`/`grpc_codegen`) |
| **L5** | `attrs`, `derives`, `lib` | Proc-macro entry points | `L0..=L4` |

Key invariants:
- `model` never imports from `extract` or `parsing`.
- `parsing` never imports from `codegen`.
- `derives` never imports from `codegen` (pure helpers like `type_to_openapi_str` live in `util`).

---

## 2. `r2e-core` Layer DAG

| Layer | Modules | Responsibility | Allowed `crate::` deps |
|---|---|---|---|
| **L0** | `type_list`, `types`, `http`, `rt`, `json` | Pure type-level primitives (`TNil`/`TCons`/`HList`/`BeanState`/`ProvisionIndex`/`Contains`/`HasBean`/`BeanLookup`/`AllSatisfied`/`TAppend`) and bottom facades | *(none)* (`types` may reference `error`) |
| **L1** | `error`, `config` | Leaf cross-cutting domains: HTTP errors & `Rejection` hub (`error`), configuration & live config (`config`) | `L0` |
| **L2** | `web`, `meta` | HTTP primitives, extractors, `RequestHead`, `PathParams`, `ClientIp`, params, multipart, validation, pagination, SSE, WS, managed resources, route/OpenAPI metadata | `L0..=L1` (+ `web` ↔ `meta`: `web` → `meta` only) |
| **L3** | `beans`, `decorators` | DI graph (`Bean`, `AsyncBean`, `Producer`, `BeanContext`, `BeanRegistry`, `BuildHList`, `BeanError`, `graph`, `resolve`, `reuse`, `lazy`, `late`, `scheduled_source`, `event_subscriber`) and guard/interceptor contracts (`Guard`, `PreAuthGuard`, `Interceptor`, `DecoratorSpec`, `Identity`, `StandardClaims`). Intra-layer direction: `decorators` → `beans` only (never `beans` → `decorators`) | `L0..=L2` (+ `decorators` → `beans`) |
| **L4** | `runtime`, `controller` | Runtime serving/shutdown/tracing/workers/listeners/HTTP trace layer (`runtime`) and controller traits (`controller`). Intra-layer direction: `controller` → `runtime` only | `L0..=L3` (+ `controller` → `runtime`) |
| **L5** | `plugin`, `builder`, `di` *(modules/bundles)*, `builtins` | Top-level assembly & extensibility: plugin system (`Plugin`, `PluginInstall`, `PluginBuildContext`), `AppBuilder` / `PreparedApp` / `RunningApp` / `App` / `launch`, feature modules (`FeatureModule`, `ModulePlugins`, `ModuleControllers`), and built-in plugins (`Cors`, `Health`, `HttpTrace`, `RequestIdPlugin`, `SecureHeaders`, `WorkerHealth`) | `L0..=L4` (L5 modules may coordinate freely) |

Key invariants:
- **`type_list` (L0)** never imports from `beans`, `builder`, `controller`, or `plugin` (`BuildHList` lives in `beans`, `PluginDeps` in `plugin`, `ControllerTuple` in `builder`, all re-exported at crate root `r2e_core::*`).
- **`error` (L1)** never imports from `web`, `decorators`, or `meta` (`impl From<T> for Rejection` lives next to `T` in `web/` and `decorators/`, `ValidationErrorResponse` + `FieldError` live in `error/validation.rs`, `PanicHookSlot` + `PanicReport` live in `error/panic.rs`).
- **`config` (L1)** never imports from `beans`, `decorators`, `runtime`, or `builder`, except the single documented trait-method bridge below.
- **`web` (L2)** never imports from `beans`, `decorators`, `builder`, or `builtins` (`PathParams`, `ClientIp`, `GuardError`, `forwarded_for`/`forwarded_ip` live in `web/request_head.rs`; `meta` is its own L2 module).
- **`beans` (L3)** never imports from `decorators`, `runtime`, `plugin`, or `di` (`lazy`, `late`, `scheduled_source`, `event_subscriber`, `graph_handle`, `service`, `LoadableConfig`, `BuildHList`, `BeanDecoFill`, `AsyncShutdownHook`, `LifecycleFuture` all live in `beans/`).
- **`runtime` (L4)** never imports from `plugin`, `builder`, or `builtins` (`BoundListener` lives in `runtime/listener.rs`, `HttpTraceLayer` in `runtime/http_trace.rs`, `RequestId` in `runtime/request_id.rs`, `WorkerHealth` in `builtins/worker_health.rs`).
- **Nothing in `L0..=L4`** imports from `plugin`, `builder`, `di/module`, or `builtins`.

### Documented Exceptions (never grow)

- `types.rs` (L0) → `error` (L1): `ApiResult<T> = Result<T, HttpError>` is a 1-file root type alias.
- `config/typed.rs` & `config/serde_config.rs` (L1) → `beans` (L3): `ConfigProperties::register_children(&self, &mut BeanRegistry)` is a public trait method generated by `#[derive(ConfigProperties)]` (frozen to avoid a breaking change for taste). File-scoped in `check-layering.py` so no other `config -> beans` edge can enter.

---

## 3. Verification

Run locally and in CI:

```bash
python3 scripts/check-layering.py
```

The script strips comments and string literals, resolves every `crate::<mod>`
reference in `r2e-macros/src/` and `r2e-core/src/`, and exits non-zero on any
layering violation.
