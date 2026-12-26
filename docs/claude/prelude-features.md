# Prelude & Feature Flags

## Prelude & HTTP Re-exports (r2e-core)

**`use r2e::prelude::*`** provides everything a developer needs — no direct `axum` imports should be necessary. The prelude includes:

- **Macros:** `Controller`, `routes`, `get`/`post`/`put`/`delete`/`patch`, `guard`, `intercept`, `roles`, `managed`, `consumer`, `scheduled`, `bean`, `producer`, `Bean`, `DecoratorBean`, `BackgroundService`, `Params`, `ConfigProperties`, `FromConfigValue`, `Cacheable`, `ApiError`, `FromMultipart` (multipart feature). The `#[async_exec]` attribute is consumed by `#[bean]`/`#[routes]` and needs no prelude import.
- **Core types:** `AppBuilder`, `HttpError`, `HttpErrorExt`, `Rejection`, `RejectionKind`, `ErrorSchema` (the error-projection hub + envelope contract — `ErrorProjector` is at the crate root, `r2e::ErrorProjector`, not in the prelude), `R2eConfig`, `ConfigValue`, `Plugin`, `Interceptor`, `ManagedResource`, `ManagedErr`, `Guard`, `GuardContext`, `Identity`, `PreAuthGuard`, `ContextConstruct`, `EventSubscriber`
- **DI / state:** `RegisterController`, `RegisterControllers` (extension traits for post-`build_state` controller registration), `RegisterModule` (`register_module::<M>()` — feature modules) + `FeatureModule` + the `module` attribute macro, `BeanLookup` (`state.bean::<T>() -> Option<T>` — the dynamic vocabulary for guards/interceptors/`ManagedResource`), `FromRequestPartsVia`, `OptionalFromRequestPartsVia`, `BeanExtract`, `PeerAddr` (`Via<T, M>` was removed with #1072 P1: the generated entry fn resolves bean-backed extractors inline). **Not** in the prelude: `BeanAccess` (`state.get::<T>()`) — import explicitly with `use r2e_core::type_list::BeanAccess;` (its blanket `get` would shadow `Deref`-reached inherent `get`s).
- **Events** (feature `events`): `EventBus` (trait), `LocalEventBus` (default in-process impl)
- **Executor** (feature `executor`): `Executor` plugin, `PoolExecutor`, `RejectedError`, `ExecutorMetrics`, `ExecutorConfig` — managed task pool exposed as `r2e::r2e_executor::*`. See `executor.md`.
- **Plugins:** `Cors`, `Health`, `DevReload`, `NormalizePath`, `SecureHeaders`, `RequestIdPlugin`, `HttpTrace`. A `#[doc(hidden)]` `Tracing` shim stays in the prelude only so a leftover `.plugin(Tracing)` hits the migration diagnostic (`docs/migration/tracing-single-path.md`); `ConfiguredTracing` is no longer in the prelude (a hidden shim remains at `r2e::ConfiguredTracing` for the same diagnostic).
- **Tracing config:** `TracingConfig`, `LogFormat`, `SpanEvents`. The rest of the tracing surface is at the crate **root**, not in the prelude: `r2e::{JsonLogConfig, TracingOptions, JsonOptions, BoxedLayer, Suppress, LogFields, capture_boot_logs, BootLogs, installed, AlreadyInstalled}` and the crate itself as `r2e::r2e_tracing` (e.g. `r2e::r2e_tracing::install`, `r2e::r2e_tracing::tracing_subscriber`). Layers are contributed with `AppBuilder::tracing_layer` / `PluginSetupContext::tracing_layer`.
- **HTTP core:** `Json`, `Routes`, `StatusCode`, `HeaderMap`, `Uri`, `Extension`, `Body`, `Bytes`
- **Extractors:** `Path`, `Query`, `Form`, `State`, `Request`, `FromRef`, `FromRequest`, `FromRequestParts`, `ConnectInfo`, `DefaultBodyLimit`, `MatchedPath`, `OriginalUri`
- **Headers:** `HeaderName`, `HeaderValue`, `Method`, plus constants: `ACCEPT`, `AUTHORIZATION`, `CACHE_CONTROL`, `CONTENT_LENGTH`, `CONTENT_TYPE`, `COOKIE`, `HOST_HEADER`, `LOCATION`, `ORIGIN`, `REFERER`, `SET_COOKIE`, `USER_AGENT`
- **Response:** `IntoHttpResponse` (R2E's contract — pair it with `r2e::http::impl_into_response!`), `IntoResponse`, `Response`, `Redirect`, `Html`, `Sse`, `SseEvent`, `SseKeepAlive`, `SseBroadcaster`
- **Middleware:** `Next` (attach functions with `Routes::middleware_fn` / `middleware_fn_with_state`)
- **Type aliases:** `ApiResult`, `JsonResult`, `StatusResult`
- **Data** (features `data-sqlx` / `data-diesel`): with exactly **one** backend enabled, its prelude joins (`DbPool`, `DbTx`, `Tx`, `DataSourceHealth`, `SqlxDataSource`+`SqlxTx` or `DieselDataSource`+`DieselTx`, plus `TenantPools`/`TenantTx` with `tenant-*`). With **both** backends enabled the mirrored names are deliberately absent (they would trip the deny-by-default `ambiguous_glob_imports` lint at every use site) — only the backend-unique names remain, and the mirrored ones are imported explicitly from `r2e::r2e_data_sqlx` / `r2e::r2e_data_diesel`. Note cargo feature unification: a workspace member enabling both backends puts every sibling app in the dual-backend case, so examples/tests import the mirrored names explicitly (an explicit import shadows the prelude glob, so it is stable under both modes).
- **Multipart** (feature `multipart`): `Multipart`, `TypedMultipart`, `UploadedFile`, `FromMultipart`
- **JSON codec** (feature `json-sonic`, off by default): switches the codec behind `r2e::json` (`to_vec`/`to_string`/`from_slice`/`from_str`, `JsonError`) and `Json<T>` from `serde_json` to `sonic-rs`. Forwarded `r2e` → `r2e-core` → `r2e-http`; additive (sonic wins when enabled). Measure on the deployment target first — `plans/json-codec-containment.md` §8. `serde_json::Value`/`json!` are unaffected.
- **WebSocket** (feature `ws`): `WebSocket`, `WebSocketUpgrade`, `Message`, `CloseFrame`, `WsStream`, `WsHandler`, `WsBroadcaster`, `WsRooms`

Additional types are available via `r2e::http::*` submodules for advanced use (e.g., `r2e::http::routing::{get, post, ...}`, `r2e::http::body::Body`).

## Feature Flags

Facade features (`r2e/Cargo.toml` `[features]` is the source of truth):

- **default** = `yaml`, `validation`, `events`, `utils` (`security` is opt-in so services without JWT avoid pulling `jsonwebtoken` + `aws-lc-rs` + `reqwest`).
- **full** = default + `security`, `scheduler`, `executor`, `cache`, `rate-limit`, `openapi`, `oidc`, `prometheus`, `observability`, `ws`, `multipart`, `grpc`, `grpc-reflection`, `grpc-web`, `static`, `tenant`, `mcp`.
- **Core sub-features (on by default, opt-out via `default-features = false`):** `yaml` (`serde_yaml` / `application.yaml` / `R2eConfig::from_yaml_str`), `validation` (`garde` request & config validation).
- **One per crate:** `security`, `scheduler` (implies `executor`), `executor`, `cache`, `rate-limit`, `oidc`, `openapi`, `prometheus`, `openfga`, `observability`, `grpc`, `mcp`, `static`, `tenant`, `data-sqlx`, `data-diesel`; `events-{iggy,kafka,pulsar,rabbitmq}` (imply `events`).
- **Sub-features:** `grpc-reflection`, `grpc-web`; `mcp-loopback` (in-process MCP sessions); `ws`, `multipart`, `json-sonic` (r2e-core); `sqlx-{sqlite,postgres,mysql}`, `diesel-{sqlite,postgres,mysql}` (driver; `sqlite`/`postgres`/`mysql` are aliases of the sqlx ones); `tenant-sqlx`, `tenant-diesel` (per-tenant pools).
- **Not in `full`, deliberately:** `metrics-facade` (a stack choice, `docs/claude/metrics-stacks.md`), `openfga`, `quic` (heavy crypto deps), `dev-reload` (never in production), `test-util` (paused clocks; leaks timer behaviour through feature unification), `data-sqlx`/`data-diesel` and their drivers.
- **Dev-graph only** (pull `r2e-test`; enable from `[dev-dependencies]`): `scheduler-testing` (`SchedulerTestExt`, `app.scheduler()`), `mcp-testing` (`pin_mcp_validator`).
- `data` is an empty compatibility marker (pagination lives in r2e-core).

Default-on core features (opt-out with `default-features = false`):

- Validation uses `garde` behind the `validation` feature (enabled by default). Types deriving `garde::Validate` are automatically validated when extracted via `Json<T>`.
- YAML loading (`application.yaml`, `R2eConfig::from_yaml_str`) sits behind the `yaml` feature (enabled by default).

Always-available (no flag):

- `#[derive(Params)]` aggregates path, query, and header params into a single DTO (BeanParam-like). Also generates `ParamsMetadata` for automatic OpenAPI parameter documentation. An unattributed field is a query parameter named after the field, and the derive reads the struct's existing `#[serde(rename_all/rename/default/skip)]` attributes, so a shipped `Query<T>` type migrates untouched (`docs/features/02-validation.md`). The 400 is a `Rejection` rendered by the route's error envelope (default `HttpError`).

## `dev-reload` Feature Flag

The `dev-reload` feature enables Subsecond hot-patching via Dioxus. It is **intentionally excluded from `full`** to never leak into production builds.

- **Facade:** `r2e = { features = ["dev-reload"] }` → enables `r2e-devtools` + `r2e-core/dev-reload`
- **Re-export:** `r2e::devtools::*` (contains `serve_with_hotreload`, `serve_with_hotreload_env`)
- **Macro support:** `r2e::app_main!(MyApp)` includes `src/app.rs`, generates the Tokio entry point, and delegates to `launch!`; `launch!` selects the normal or Subsecond loop at compile time
- **Tracing ordering:** both macros (and `r2e::launch`) call `capture_boot_logs()` before `App::setup`, so what `setup` and plugin `setup`s log is buffered; `build_state()` installs the subscriber once, from the `tracing:` section plus the contributed `.tracing_layer(..)`s, and replays the buffer. Under `dev-reload` the first cycle installs; `setup` and the capture run once, outside the hot-patch loop; later cycles' `build_state()` keeps that subscriber (their contributed layers are dropped with one DEBUG line). A boot that dies before the install writes the buffered lines to stderr. There is no `tracing = …` argument any more (compile error naming `docs/migration/tracing-single-path.md`): `tracing.enabled: false` installs nothing.
- **CLI:** `r2e dev` runs `dx serve --hot-patch` with `dev-reload` feature enabled
- **`PreparedApp<T>`** is always available (not gated) — separates app building from serving
