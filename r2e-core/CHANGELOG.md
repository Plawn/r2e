# Changelog — r2e-core

All notable changes to `r2e-core` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); the version is this
crate's own (pre-1.0: a breaking change bumps the minor, anything else the
patch).

Write entries under `[Unreleased]` in the PR that makes the change. A release
PR (`scripts/bump-version.sh`) turns that section into `[X.Y.Z] - date`, and
`.github/workflows/release.yml` publishes the crate, tags `r2e-core-vX.Y.Z` and
uses the section as the GitHub release notes.

Up to 0.6.0 the whole workspace was released in lockstep; that history lives
in the root [`CHANGELOG.md`](../CHANGELOG.md).

## [Unreleased]

## [0.14.0] - 2026-12-27

### Breaking

- Feature-gated `garde` behind `validation` and `serde_yaml` behind `yaml` (CT-3).
  Both are enabled in `r2e-core`'s `default = ["validation", "yaml"]`, so default
  consumers are unaffected; crates depending on `r2e-core` with
  `default-features = false` must opt into `validation` and/or `yaml` if they use
  `garde::Validate`, `From<garde::Report> for Rejection`, `application.yaml`, or
  `R2eConfig::from_yaml_str`.
- `ProvisionIndex` (CT-5) & chunked `HBlock` state: widened `ProvisionIndex` to a
  two-tier 16×8 (128-slot `SuperBlock` over 16-slot `Block`) index for `TCons`
  provisions and 16-slot `StateBlock` for `HCons` state, with 16-stride unrolling
  of `BuildHList`, `AllGroupsSatisfied`, and `BeanLookup` (and `BuildHList::Output`
  no longer requires `Clone` since `BeanState<L>` wraps `Arc<L>`). `BuildHList`
  now materializes states of 16+ beans into 16-slot `HBlock<(T0..T15), Tail>`
  blocks instead of flat `HCons` chains, reducing `Send`/`Sync` auto-trait and
  `HasBean` depth from $N$ to $N/16$ (eliminating the ~125-bean `#![recursion_limit]`
  ceiling). Fluent `AppBuilder` chains and `state.get::<T>()` are unaffected;
  generic code spelling `BuildHList::Output` as flat `HCons`, spelling
  `ProvisionIndex::Index` directly, or wrapping a non-`TNil`/`HNil`-terminated
  custom tail should follow `docs/migration/di-provision-index.md`.
- Unified the two `ParamLocation` enums (`r2e_core::di::meta::ParamLocation` and
  `r2e_core::web::params::ParamLocation`) into a single type defined in
  `r2e_core::web::params` and re-exported at `r2e_core::di::meta::ParamLocation`
  (and crate root), with a shared `ParamLocation::rejection_kind()` method.
- `ConfigValue` is now `#[non_exhaustive]` and adds `ConfigValue::Secret(SecretString)`
  so secrets resolved from external providers and `${file:...}` are redacted by
  construction in `Debug`, `R2eConfig`, `LiveConfigSnapshot`, `R2eConfig::tree()`,
  and serde deserialization errors. `FromConfigValue` for `String`, integers,
  floats, `bool`, `Duration`, `PathBuf`, and `SerdeConfig<T>` accepts
  `ConfigValue::Secret` seamlessly.
- `ConfigProvider::load` is now `async` (returning a boxed `Send` future,
  symmetric with `ConfigProvider::watch`) and executes in Phase 2 inside
  `try_build_state().await` with access to the Phase-1 bootstrap configuration.

### Added

- `SecretString`: redacted-in-`Debug`, no-`Display`, no-`Serialize`, `Arc`-backed
  secret value with constant-time equality and zeroize-on-drop, implementing
  `FromConfigValue` and `serde::Deserialize`.
- Two-phase async secret loading and prefix-routed secret providers on
  `AppBuilder`: `.with_secret_provider(...)`, `.with_secret_source(prefix, ...)`,
  `.with_secret_resolver(prefix, ...)`, `.override_secret_source(prefix, ...)`,
  `.override_secret_provider(...)` (first-wins pinned test/dev overrides), and
  `.with_secret_refresh_cooldown(...)` (order-independent with `.load_config::<C>()`).
  New traits `SecretProvider` (configured from Phase-1 bootstrap YAML via
  `SecretProviderContext`, automatically skipped when unreferenced and unconfigured)
  and `SecretSource` (`resolve`, `resolve_batch`, `refresh`, `refresh_batch`,
  supervised `watch` via `supervise_secret_watch`), plus built-in
  `InMemorySecretSource` and `DisabledSecretSource`.
- Compiled secret template dependency graph inside `LiveConfigRegistry`:
  `SecretUpdateSink` (`set`, atomic `set_many`, `set_error`, `set_all_errors`,
  `mark_healthy`) automatically re-renders impacted YAML keys (including
  interpolated strings, lists, maps, and 1-to-N fan-out) while preserving pins,
  deduplicating unchanged values, preventing env-var double-interpolation,
  preserving `${file:...}` taint, and propagating `is_stale()`.
- Cancellation-safe single-flight on-demand secret refresh (`LiveConfig::refresh()`,
  `LiveConfigRegistry::refresh_key()`, `refresh_secret()`, and batch
  `refresh_prefix()`), dynamic runtime secret lookup (`secret_source()`,
  `resolve_secret()`, `resolve_secret_ref()`), provider health introspection
  (`SecretProviderStatus`, `secret_provider_statuses()`, `has_stale_secrets()`),
  `R2eConfig::is_secret()`, `LiveConfigSnapshot::is_secret()`, and
  `R2eConfig::load_with_secret_providers()`.

### Changed

- `AppBuilder::with_layer`, `with_layer_in`, `with_layer_fn`, `with_layer_fn_in`,
  `with_service_builder`, `shutdown_grace_period`, `drain_timeout`, and
  `drain_timeout_unbounded` are now available on any `AppBuilder<T, P, R, Mods>`
  phase (including `NoState` after `.provide()` / `.register()`).
- Eliminated double-boxing in `PluginBuildContext` → `EffectSet` → `DeferredContext`
  by storing effects in direct typed buckets.
- Colocated `runtime/http_trace.rs` next to `builtins/http_trace/` (keeping
  `r2e_core::runtime::http_trace` re-exports intact).
- Replaced the deprecated `serde_yaml` (`unsafe-libyaml` C backend) behind the
  `yaml` feature with pure-Rust `yaml-rust2` (`default-features = false`),
  removing C compilation from default `r2e` builds.

### Breaking

- Removed unused and deprecated public items from `r2e-core`:
  - `CONFIG_REGISTRY`, `RegisteredSection`, `register_section`, and
    `registered_sections` (unused global config registry);
  - `R2eState` (`r2e_core::state` module; use `Clone + Send + Sync + 'static` directly);
  - `LifecycleController<T>` (superseded by `#[on_start]` / `#[pre_destroy]` on controllers);
  - `LaunchOptions` and `launch_with` (empty shell since `tracing:` config replaced
    `LaunchOptions.tracing`; call `launch::<A>()` directly);
  - `Lazy<T>` wrapper (superseded by transparent `#[bean(lazy)]`);
  - `impl<S: BeanLookup> BeanLookup for Arc<S>` (unused legacy impl);
  - `impl From<GuardError> for Response` (bypassed the `Rejection` hub; guards return
    `Result<(), Rejection>` and `From<GuardError> for Rejection` remains).
- `MailboxError` gains `AlreadyAttached(usize)` for duplicate `Mailboxes::attach` calls
  (previously returned `MailboxError::Closed(id)`).

### Fixed

- `load_plugin_config_from` returns `Err(BeanError::PluginBuild { .. })` on invalid
  plugin configuration instead of panicking inside `try_build_state()`.
- `BeanError::source()` now returns `Some(err)` for `BeanError::MissingConfigKeys`.
- `FromConfigValue for u64` now parses string values larger than `i64::MAX`, matching
  `ValueDeserializer`, and both share `parse_bool_str`.
- `SecureHeaders` now reports invalid header values as a `PluginBuildError` at boot
  instead of silently dropping them.
- `Mailboxes::send_to` / `try_send_to` roll back `mailbox_sends` and crossing counters
  when delivery fails.
- `WorkerHarness` now installs an `ExitGuard` (preventing `WorkerInfo` TLS leaks on
  panic) and `r2e_worker` span matching `sharded::serve_sharded`.
- `BeanRegistry::resolve_reusing` skips dev-reload `forced_rebuild` closure computation
  on production boots (`reuse.is_none()`).
- `dev-reload` cycle cache statics are consolidated under a single `DevCycleState`
  mutex for atomic commit/rollback/invalidation.

### Changed

- Built against `r2e-http` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-http/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-http-v0.9.0/r2e-http/CHANGELOG.md)).
- Built against `r2e-macros` 0.16.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.16.0/r2e-macros/CHANGELOG.md)).

## [0.13.0] - 2026-12-16

### Breaking

- Controller and service dependency checks on `BeanState<L>` now use
  `L: ProvisionIndex` and `L::Index: Contains<T, I>`. Generic helpers can
  bound `BeanState<L>: Contains<T, I>` directly. Custom lists can set
  `type Index = Self`. Inferred builders, `Here` and `There` witnesses and
  runtime access are unchanged. See the [migration guide](../docs/migration/di-provision-index.md#controller-and-service-dependencies).

- `BeanError::DuplicateBean` and `BeanError::BeanBuild` gain a field each, so
  bean-graph diagnostics name the feature module that owns the bean (#1492):
  - `DuplicateBean { type_name: String, owners: Vec<String> }` — one rendered
    label per registration of the type, in registration order (`"app"`,
    `"module 'Billing'"`), the same labels as `DuplicatePlugin::owners`;
  - `BeanBuild { bean: &'static str, module: Option<&'static str>, source }`
    — the short name of the module whose `providers(..)` registered the bean,
    `None` for an app-level one.

  Migration: a pattern naming every field adds `..` (or binds the new field)
  — `BeanError::DuplicateBean { type_name, .. }`,
  `BeanError::BeanBuild { bean, source, .. }`; code constructing the variants
  adds `owners: vec![]` / `module: None`. `matches!(e,
  BeanError::DuplicateBean { .. })` is unaffected, and `type_name` / `bean`
  are still the bare type name.

  `Display` changes with it. A type registered twice with a module involved
  reads `Bean of type 'T' is registered more than once: by module 'A' and by
  module 'B'. …` and proposes one exported provider or a newtype per module,
  instead of the `with_default_bean` / `override_bean` recipe that does not
  apply to two modules; a failing constructor or producer of a module's bean
  reads `Bean 'T' (provided by module 'M') failed to build: …`. App-level
  registrations keep the messages they had, and `BeanBuild`'s `source()` is
  unchanged. Documented alongside: construction order of unrelated beans is
  an implementation detail (`docs/claude/beans-di.md` § Construction order),
  and a bean kept private to a module is a `pub struct` in a private `mod`.

### Added

- `Rejection::from_rendered(Response)`: a rendered HTTP error read back as a
  typed rejection (kind from the status, message from the body's `"error"`
  string), used by the gRPC and MCP projections of `ApiError` types (#1645).

- `SerdeConfig::<T>::unread_keys(config, prefix)` returns the config keys
  present in a section that no field of `T` read (#1477): a misspelt key
  comes back as its full r2e key (`memory.retentoin`), every unknown key in
  one call, sorted, a skipped subtree once by its root. The tracked read goes
  through the same deserializer as `load_config`, so the string coercions
  (`${VAR}` / `R2E_*` into integers and bools) are unchanged. No false
  positive; unknown keys next to a `#[serde(flatten)]` field and inside
  internally tagged / untagged enum variants are not seen (serde buffers
  them). Read at the root, the list includes the framework's own sections
  (`server`, `tracing`, …) as is — the caller filters. Nothing changes for
  code that does not call it.

- `WsStream::split()` returns a `WsWriter` and a `WsReader` to read and write
  a session from two tasks without losing what the stream enforces (#1504).
  Until now that took `into_inner()` and a raw split, which dropped the `1001`
  close on shutdown, the closing handshake and the `1009` answer. The halves
  keep them: on shutdown the session is closed with `1001` once, by whichever
  half is used first (`WsReader::next` then reports `None`, a `WsWriter` call
  fails with `WsError::Closed`); the read half answers an oversized message
  with `1009` (with the `set_too_big_reason` wording); `WsWriter::close` /
  `close_with` bound the reason and run the closing handshake through the
  read half, within one budget for the write and the wait (1 s, 150 ms once
  the app is shutting down — a peer that stopped reading cannot park them);
  the read half gets the answer to the peer's own close frame written before
  it reports the end. Once the session is closed — shutdown, `1009`, a
  `close*` call, or the read half ending (the peer's close frame, a receive
  error, the end of the stream) — every
  `WsWriter` call fails with `WsError::Closed`, a call parked on the socket
  included, and `WsReader::next` reports `None`. The session stays on the
  tracked lane: the handler still owns it, and has to stop the task it gave
  the write half to. The halves do not implement `Sink`.

- `WsStream::set_too_big_reason` words the `1009` Message Too Big close
  frame (#1529). The reason was the fixed `"message too big"`; a session can
  now give a closure called, when an oversized message arrives, with the size
  that broke the bound and the bound (`web::ws::MessageTooBig { size, limit }`).
  Its result is bounded like any close reason (123 bytes, cut on a UTF-8
  boundary). Without the call the frame is unchanged.

### Changed

- HTTP, SSE and WebSocket routes share the implementation of parameter
  metadata, schema probes and rejection collection across controllers.
  This reduces the code that applications compile for each route.

- Faster compile-time dependency checks for large bean graphs. `build_state()`
  and `try_build_state()` now resolve each slot within its eight-type tuple.
  The builder API, state layout and runtime bean resolution are unchanged.

- An `#[sse]` method returning an alias of `Result` gets a diagnostic that
  names the cause (#1657): `` `#[sse]` cannot stream `Result<..>`: it is not a
  `Stream` ``, with a note to spell `Result<S, E>` out. The bound sits on
  `web::sse::until_shutdown` (new `#[doc(hidden)]` marker `SseStream`,
  implemented for every `Stream`): no codegen change, no behaviour change.

- Documented on `merge_router` that merged routes are absent from the route
  metadata (#1502): `with_meta_consumer::<RouteInfo, _>` and the OpenAPI
  document only see controller routes, and nothing lists the final router
  (the backend router does not expose its route table). No behaviour change.

- The WARN `build_state()` logs when a `tracing` subscriber installed before
  the builder makes it drop the contributed layers now says who contributed
  them and what to do (#1493): `r2e: 3 tracing layer(s) ignored (app: 1,
  McpServer: 2): a subscriber was installed before the builder, and a layer
  cannot be added to an installed subscriber. Either let build_state()
  install it — … — or keep yours: add each contributor's layers to your own
  subscriber … and set `tracing.enabled: false` …` (was `N tracing layer(s)
  ignored: a subscriber was installed before the builder; set
  `tracing.enabled: false` to silence`). Behaviour is unchanged: the foreign
  subscriber still wins and the layers are still dropped.

### Fixed

- Eager constructors can now depend on lazy beans, including transitive
  async dependencies. A failed constructor in that chain returns a
  `BeanBuild` error. Unused lazy slots no longer keep the graph alive.
- The injected `ShutdownToken` now signals an aborted start even when worker
  validation or listener setup fails before the first lifecycle hook runs.
  A controller `#[post_construct]` error also signals synchronous plugin
  shutdown hooks, as an `#[on_start]` error already did.
- Live config writers now advance versions atomically. A concurrent error
  report can no longer overwrite a newer value with an older snapshot.
- Under `dev-reload`, stopped graphs get fresh shutdown tokens and edits to
  typed settings reach their transitive consumers. Existing live handles
  follow pin changes. A rejected build restores the preceding boot config,
  pins and live values while preserving newer writes to unpinned keys.
- Unclosed placeholders and reference cycles no longer echo the containing
  config value in error messages.

- A streaming `WsWriter` now checks for a claimed close under the socket
  lock. This prevents a cancelled send from taking the wake-up needed to
  finish the read half's close reply on a busy connection.
- `WsStream::next` and `WsReader::next` are cancel-safe for the peer's close
  frame and for the receive error of an oversized message (#1655): it is
  parked before the bounded wait for the answer (the close reply, the `1009`)
  to be written, and a call dropped in that wait yields it on the next call —
  the answer itself may then stay unwritten. A `WsWriter` call that loses the
  socket to a close claimed meanwhile fails with `Closed`, not `Send`.
  A `WsWriter::close_with` that crosses the peer's own close frame still
  gets the answer to it written, so the peer sees a closing handshake.
- An `Opaque` rejection re-wrapped by a non-passthrough envelope keeps the
  carried response's headers (#1527). A refusal built as a `Response` — say an
  identity extractor's `401` with a `WWW-Authenticate` challenge — used to
  come out of `error_projection` (`opaque_passthrough = false`) as the
  envelope's body with the challenge gone; that hit `#[ws]` routes hardest,
  since they always project through the app envelope. `Rejection::project`
  now merges those headers after the rejection's own (same per-name rule:
  the envelope's and the hub's win), skipping the ones that describe the
  dropped body (`Content-Type`, `Content-Length`, `Content-Encoding`,
  `Content-Language`, `Content-Location`, `Content-Range`,
  `Content-Disposition`, `Transfer-Encoding`, `ETag`, `Last-Modified`).
  Envelopes that set `opaque_passthrough = true` (`HttpError`) are unchanged.

- Generated `#[ws]` routes judge the WebSocket handshake before pre-auth
  guards, identity and guards (#1526), through the new hidden codegen helper
  `web::ws::__judge_handshake`. A missing upgrade state (`426`) is deferred
  until after the pipeline. See the `r2e-macros` changelog for the wire
  change.

- `WsStream::close_with` bounds the close reason (#1528). A control frame
  carries at most 125 bytes, 2 of them the code; a longer reason made the
  close frame unsendable (the peer saw a protocol error instead of the close
  code) while `close_with` still returned `Ok(())`. The reason is now
  truncated to 123 bytes, cut back to a UTF-8 character boundary.

- `WsStream::next` flushes the answer to the peer's close frame before
  yielding it (#1651). The answer was only queued, so `on_each`,
  `run_ws_handler`, `next_text`, `next_json` — and any loop that stopped on
  `Message::Close` — dropped the socket with it unwritten: the client saw a
  reset (`1006` in a browser). The flush is bounded by the close budget
  (#1655). After the peer's close frame,
  `next` reports `None`, `send*` / `close_with` fail with `WsError::Send`
  wrapping `AlreadyClosed`, `close()` returns `Ok(())`, and `into_inner()`
  returns a terminated socket.

- `WsStream::close` / `close_with` are bounded like `WsWriter::close*`
  (#1651): one budget for writing the close frame and waiting for the answer,
  `CLOSE_HANDSHAKE_TIMEOUT`, cut to `SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT` once the
  app starts shutting down. The write used to be unbounded, so a peer that
  stopped reading could park the session on it until `shutdown_grace_period`.
  When the budget runs out before the frame is written, the call now fails
  with `WsError::Closed`; a written frame still gives `Ok(())`, answered or
  not.

### Changed

- Built against `r2e-http` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-http/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-http-v0.8.0/r2e-http/CHANGELOG.md)).
- Built against `r2e-macros` 0.15.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.15.0/r2e-macros/CHANGELOG.md)).

## [0.12.1] - 2026-11-29

### Fixed

- WebSocket close frames no longer get lost when the peer is still writing
  (#1499). `WsStream::close()` and the `1001 Going Away` sent at shutdown now
  run the closing handshake: after the close frame is written, inbound frames
  are read and discarded until the peer's close frame, bounded by
  `CLOSE_HANDSHAKE_TIMEOUT` (1 s) and `SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`
  (150 ms). Before, the socket was dropped with unread data, the kernel reset
  the connection, and the client saw `1006` instead of the close code.
  `close()` on a peer that never answers now takes up to 1 s to return, and
  `next()` returns `None` after it.
- A message over `max_message_size` / `max_frame_size` is answered with a
  `1009` Message Too Big close frame (#1503) instead of a bare disconnect.
  `next()` still yields the receive error, then `None`.
- Two router fallbacks are now reported by R2E, at the registration (#1501).
  A second fallback — a controller `#[fallback]`, or a router with
  `.fallback(..)` passed to `merge_router` / `register_routes` — panics with a
  message naming both registrations (controller type, call site) and the way
  out (`Routes::nest`), instead of the backend's `Cannot merge two Routers
  that both have a fallback` raised from `build()`.
- A hand-written router fallback registered next to `error_projection::<E>()`
  logs a warning at boot: it answers every unmatched request of the
  application in its own format, outside the error envelope. The behaviour is
  unchanged and now documented on `register_routes` / `merge_router`.
- A route method's `#[inject(identity)]` parameter reuses the controller's
  struct-level identity of the same type instead of extracting it a second
  time (#1500) — one JWT validation / directory lookup per request instead of
  two. Backed by the hidden `web::extract::IdentityReuse` probe, called by the
  `r2e-macros` release that ships with this one.

### Changed

- Crate README and crate-level rustdoc refreshed in the documentation audit (#171). No code change.

### Added

- `WsStream::close_with(code, reason)`: close with an application close code,
  through the same closing handshake.
- `web::ws::CLOSE_MESSAGE_TOO_BIG`, `CLOSE_HANDSHAKE_TIMEOUT` and
  `SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`.

## [0.12.0] - 2026-11-24

### Breaking

- The builder's requirement list is now a list of groups — one per
  registration (`TCons<Deps, R>`), checked with `AllGroupsSatisfied` against an
  eight-slot provision index at `build_state()`. Registration methods no longer
  bound `R`; `.plugin()` and `PluginInstall::install` take
  `Required: PushRequired<R>` instead of `R: TAppend<Required>`. This reduces
  downstream type-checking time for large registration chains (100 beans × 10
  dependencies: rustc stack overflow → 0.55 s) and makes `recursion_limit`
  depend on the number of beans only. The fluent builder syntax and
  materialized state layout are preserved.
  [Migrate explicit generic bounds](../docs/migration/di-provision-index.md).

### Added

- WebSocket size limits (#1469): the `#[ws]` arguments `max_message_size` and
  `max_frame_size` bound what a session reads. With a message limit, the frame
  limit is clamped to it, so an oversized message is refused on its frame
  header and closes the connection without being buffered in full. Routes
  that set neither keep the defaults (64 MiB / 16 MiB).

### Fixed

- `R2eConfig::tree` — and so `SerdeConfig<T>` — returns a YAML subtree as it
  was written (#1471). An empty table (`limits: {}`) is an empty map instead
  of a missing field; a mapping key keeps its dots (`gpt-4.1` no longer reads
  as `gpt-4` → `1`); a digit-only mapping key (`"0"`, `200`) stays a key
  instead of turning its parent into a list. Flat access (`get("a.b")`,
  `sub_keys`, `has_prefix`) is unchanged, and an empty table still does not
  make `has_prefix` true. An override written by dotted key
  (`override_config_value`, a provider, `R2eConfig::set`) reaches a dotted map
  key: `models.gpt-4.1.timeout` lands under `gpt-4.1`. The `R2E_` overlay
  still cannot address a key containing a dot or a dash (strict `_` → `.`).
- A non-string YAML mapping key (`200:`, `true:`) is stored under its YAML
  spelling (`200`) instead of a debug rendering (`Number(200)`).
- `${...}` placeholders are parsed with matched braces (#1472). A default may
  hold a placeholder (`${A:${B:x}}`), and a resolved value that contains a
  placeholder is rendered in turn. A variable that refers back to itself
  (`V=${V}`, or `A` → `B` → `A`) used to hang the boot; it is now
  `ConfigError::Load("Placeholder cycle A -> B -> A in: …")`.
- A missing variable no longer hides the next one: `ConfigError::NotFound`
  names every unresolved reference of the whole config, comma-separated
  (`"DB_URL, env:TOKEN"`). With a single missing variable the error is
  unchanged.

### Changed

- The default syntax is now specified and tested: everything after the first
  colon is the default, verbatim, used only when the variable is not set (a
  variable set to the empty string stays empty). `${VAR:-1}` is `-1` and
  `${VAR:}` the empty string; there is no shell-style `:-` operator, so
  `${VAR:-fallback}` yields `-fallback` — write `${VAR:fallback}`.

### Changed

- Built against `r2e-macros` 0.13.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.13.0/r2e-macros/CHANGELOG.md)).

## [0.11.0] - 2026-11-22

### Breaking

- `ParamInfo` gains `schema: Option<serde_json::Value>` and is now
  `#[non_exhaustive]` (#1441): a struct literal no longer compiles. Build it
  with `ParamInfo::new(name, location, param_type, required)` and, for a
  schema, `.with_schema(Some(value))`; fields stay public for reading. Code
  that only goes through `#[derive(Params)]` / `#[routes]` is unaffected, but
  needs `r2e-macros` 0.12.0 (released alongside).

### Added

- WebSocket subprotocols (#1447): `WsStream::protocol()` returns the
  subprotocol selected by `#[ws(.., protocols = [..])]`, and
  `web::ws::requested_protocols(&HeaderMap)` lists what the client offered in
  `Sec-WebSocket-Protocol` — usable from a `Guard` / `PreAuthGuard`, which run
  before the upgrade.
- The prelude re-exports the `#[method]` attribute (MCP extension methods,
  #1444).
- A route parameter publishes its type's own JSON Schema (#1441).
  `di::meta::param_schema_of::<T>()` (feature `openapi`) is the inline schema
  of a `T: JsonSchema` — sub-schemas inlined, no `$schema` / `title` — and
  `None` for a recursive type. `#[derive(Params)]` and `#[routes]` reach it
  through an autoref probe, so a field whose type lacks `JsonSchema` compiles
  unchanged and keeps `ParamInfo::schema == None`.

### Changed

- Built against `r2e-macros` 0.12.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.12.0/r2e-macros/CHANGELOG.md)).

## [0.10.1] - 2026-11-17

### Changed

- Request ids are minted with `uuid`'s `fast-rng` feature (a thread-local
  CSPRNG, reseeded from the OS) instead of one OS entropy call per id:
  `HttpTrace` / `RequestIdPlugin` spend ~60 ns instead of ~730 ns on a request
  that carries no inbound `x-request-id` — excluded paths (`/health`,
  `/metrics`) included since 0.10.0. Ids keep the same shape (UUID v4). Apps
  that did not already have `rand` in their tree gain it as a transitive
  dependency.

## [0.10.0] - 2026-11-10

### Breaking

Migration guide: [`docs/migration/layer-slots.md`](../docs/migration/layer-slots.md).

- **Layer bands (#1299).** The position of an HTTP layer is decided by the
  band it declares — `LayerSlot::{Trace, Metrics, Cors, Auth, App}`, outer to
  inner — instead of the order of the `.plugin(..)` calls; install order only
  applies inside a band. Built-ins declare theirs: `HttpTrace` and
  `RequestIdPlugin` → `Trace`, `Cors` and `SecureHeaders` → `Cors`. Nothing
  stops compiling, but stacks change:
  - `AppBuilder::with_layer` / `with_layer_fn` are now `LayerSlot::App`, the
    **innermost** band — they used to end up outside every plugin layer. A
    hand-built CORS layer must move to `with_layer_in(LayerSlot::Cors, ..)`.
  - Routes added by a `with_layer_fn` closure (`nest`/`merge`) are now wrapped
    by the layers of the four outer bands, auth gates included.
  - A plugin's `ctx.add_layer(..)` is `LayerSlot::App`: inside tracing,
    metrics, CORS and auth gates whatever the install order.
  - `DeferredContext.layers` (`#[doc(hidden)]`) is now
    `Vec<(LayerSlot, LayerFn)>`.

### Added

- `LayerSlot` (crate root, `plugin`, prelude), `PluginBuildContext::add_layer_in`,
  `DeferredContext::add_layer_in`, `AppBuilder::with_layer_in` /
  `with_layer_fn_in` (#1299): declare the band of a layer.

- `HttpTrace` carries the request context (#1290): `with_request(|span,
  state| ..)` and `with_request_state::<T, _>(|span, slot| ..)` (crate root
  and prelude) give any code running under a traced request — a bean, a
  repository, no HTTP type in the signature — the **request** span and the
  `MakeRequestSpan::make_state` slot. They return `None` outside a request,
  on an excluded path, with `trace.enabled: false`, on a slot-type mismatch
  and in a task spawned from the handler. An app no longer needs its own
  `task_local!` and wrapper layer to record `session_id`-style fields from
  deep in the call stack.
- `Layered<C>` + derived overlay (#1291): the builder > file > preset
  precedence of a config-driven plugin is one type instead of a hand-written
  `.or(file.x).or(preset.x)` chain per knob. `ConfigProperties` gains two
  provided items — `const LAYERABLE: bool` (`false` by default) and
  `fn overlay(self, under: Self) -> Self` (returns `self` by default) — both
  generated by `#[derive(ConfigProperties)]`; manual impls keep compiling.
  `r2e_core::config::Layered<C>` holds the builder tier (`set`,
  `with_explicit`) and the preset tier (`with_preset`, `set_preset`,
  `replace_preset`) and `resolve(file)` folds the three; a `C` with a plain
  (non-`Option`) field is refused at compile time, since it could not express
  "unset" and would smother the file. `HttpTrace` and `Cors` are built on it;
  `Cors::preset(CorsConfig)` is new (a whole-section tier below the file,
  which `default_origin(s)` now writes into). No behaviour change for
  existing builders.
- `Cors` is on the typed-config contract (#1288): `type Config = CorsConfig`,
  prefix `cors` — `allowed-origins` (`*`, `scheme://host`, `scheme://host:port`,
  `scheme://host:*`), `allowed-methods`, `allowed-headers`, `expose-headers`,
  `allow-credentials`, `max-age`, plus `cors.enabled`. `Cors::new()` reads the
  section; `default_origin(s)` is a tier below the file; builder setters
  (`allowed_origins`, `allowed_methods`, `allowed_headers`, `expose_headers`,
  `allow_credentials`, `max_age`) win over it. Every origin is validated at
  boot and a malformed entry fails the boot naming it; nothing configured is
  permissive (with a warning) under the `dev` profile and a boot error
  elsewhere; `allow-credentials` with `*` origins or unset methods/headers is
  a boot error instead of a per-request tower-http panic. `Cors::permissive()`
  (= `allowed_origins(["*"])`) and `Cors::custom(layer)` are unchanged; the
  module moved to `builtins::cors` (`Cors`/`CorsConfig` re-exported from
  `builtins` and the prelude).
- `AppBuilder::r2e_config()` docs no longer teach reading the config mid-chain
  to construct a plugin: a config-driven plugin declares `type Config`.

### Changed

- `HttpTrace` resolves and echoes `x-request-id` on **excluded** paths too
  (#1290). An excluded request used to be an untouched pass-through, so
  `/health` only answered with an id when `RequestIdPlugin` was installed as
  well; the id is now governed by `trace.request-id` alone. Excluded requests
  still get no span, no summary event and no request context.

### Changed

- Built against `r2e-macros` 0.11.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.11.0/r2e-macros/CHANGELOG.md)).

## [0.9.2] - 2026-11-04

### Added

- `#[doc(hidden)]` builder hooks for the per-type endpoint core store
  (#1215): `AppBuilder::endpoint_core_or_insert::<C>(make)` returns the one
  `Arc<C>` core of a type for this builder (constructing it on first use).

- `GuardContext::from_parts(parts, method_name, controller_name, identity,
  path_params)` (#1213): builds the guard context from a request head
  (`peer_addr` read from the `ConnectInfo<SocketAddr>` extension). The one
  constructor HTTP routes, MCP members and gRPC methods go through; the
  struct's fields are unchanged and stay public.

- `ModuleEndpoints<T, W = ()>` gains an inference-only witness parameter
  (#1213; default `()`, so existing impls and bounds still compile): a
  transport whose endpoints are generic over the state (`GrpcService<S, W>`)
  threads its per-endpoint witnesses through feature modules. The
  `ModuleList` cons impl carries the endpoint witness beside the controller
  one: its witness tuple now nests `(controllers, endpoints)` per module —
  `((WC, WE), WR)` where it was `(WC, WR)`. `ModuleList` is an
  inference-only fold that user code never names (its own docs say so), so
  the reshaped witness is not a source break — which is why this is filed
  under Added, not Breaking. The trait is now `#[doc(hidden)]` to make that
  contract explicit.

- `web::extract::CloneVia<M>` (`#[doc(hidden)]`, #1210): the marker-indexed
  `Clone` bound `#[controller]` puts on the generated request-data type, so a
  controller with a non-`Clone` request-scoped field keeps compiling and only
  a consumer that clones the data (an MCP service) sees the missing `Clone`.

### Changed

- A controller type registered more than once on one builder (#1215) used to
  get one independent core per controller registration (e.g. two prefixed
  `#[module]` mounts) — each constructed, `#[post_construct]`/`#[on_start]`/
  `#[pre_destroy]` run, consumers and scheduled tasks registered per core.
  It now gets ONE shared core whose lifecycle,
  consumers and scheduled tasks are wired once by the first controller
  registration, while its routes are still mounted on every registration.
  Controller registrations made on the pre-state builder are still discarded
  at `build_state()`/`with_state()` (routes and hooks, as before), and the
  core store is now reset with them.

- Every boot-time configuration banner (`=== CONFIGURATION ERRORS … ===`) is
  rendered by one formatter, `#[doc(hidden)] pub`
  `r2e_core::config::ConfigErrorReport` (#1214): `BeanError::ControllerConfig`
  / `EndpointConfig`, the `register_controller` / `spawn_service` panics and
  the `server.drain-timeout` panic. The output is byte-identical (pinned by
  `r2e-core/tests/config/report.rs`).

- Re-pins `r2e-macros` 0.10.0 (#1213 / #1215, a codegen-contract break cut
  with `--no-propagate`): a registry build of this crate resolves the one
  macro crate version matching its codegen contract. No API change.

## [0.9.1] - 2026-11-01

### Added

- `build_state()` logs **one INFO line** when it installs the tracing
  subscriber (#1192), with the effective options and their provenance:
  `r2e: tracing installed: format=pretty filter="info" ansi=auto:off
  span_events=close source=defaults`. `source=config` when the loaded
  configuration has any `tracing.*` key (YAML or `R2E_TRACING_*`); the filter
  is marked `(RUST_LOG)` when `RUST_LOG` overrides `tracing.filter`;
  `ansi=auto:on|off` is the unset default resolved against stdout;
  `console=off` and `layers=N` appear when relevant. Nothing is logged when
  the install does not happen (`tracing.enabled: false`, a foreign
  subscriber, a second boot).
- `build_state()` logs **one WARN** when it installs the subscriber while no
  boot-log capture was in place (#1192) — a hand-written `main` that calls
  `build_state()` without `r2e::launch`, whose earlier logs went nowhere:
  `r2e: no boot-log capture was active: anything logged before build_state()
  was dropped. Use r2e::launch (env reads and upstream waits belong in
  App::setup), or call `let _boot = r2e::capture_boot_logs();` first in main`.
  `launch` / `app_main!` / `TestApp::boot` capture, so they never see it.

## [0.9.0] - 2026-10-31

### Breaking

Migration guide: [`docs/migration/tracing-single-path.md`](../docs/migration/tracing-single-path.md).

- **One tracing path.** `build_state()` installs the process-global
  subscriber, first thing, from the loaded `tracing:` section plus the layers
  contributed with `.tracing_layer(..)`; nothing else installs it. Removed
  (each leftover use fails to compile naming the guide): the `Tracing` and
  `ConfiguredTracing` plugins (`ConfiguredTracing` also leaves the prelude),
  `init_tracing`, `init_tracing_from_config`, `init_tracing_with_config`,
  `try_init_tracing_with_config`, `ensure_tracing_installed`;
  `LaunchOptions.tracing` (`LaunchOptions` is now field-less and
  `#[non_exhaustive]`); `SubscriberAlreadyInstalled` (use `AlreadyInstalled`),
  `resolve_tracing_options`, `tracing_options_of` and the `TracingOptions` →
  `TracingConfig` conversion. `#[r2e::main]`, `#[r2e::test]` and
  `#[r2e::test_suite]` no longer install a subscriber (`tracing = …` is
  rejected by `r2e-macros`).
- The process-global subscriber registries were removed with `r2e-tracing`'s
  surface: `contribute_layer`, `late_layers`, `LateLayers`, `NotWired`,
  `suppress`, `suppress_error`, `is_suppressed`, `NoiseRule`, `NoiseFilter`,
  `add_enricher`, `FieldEnricher`, `EnrichContext`, `set_console_factory`,
  `ConsoleFactory`. Contribute a layer instead: `Suppress::error(target,
  message)` for a benign event, a layer writing `LogFields` for console
  fields, `tracing.console: false` + your own `fmt` layer for a custom
  console.
- `TracingConfig` is `#[non_exhaustive]` (build it with `default()` + `with_*`
  or bind it), gains `enabled` and `console`, and `JsonLogConfig` is its
  nested `json` field (`tracing.json.*` keys unchanged).

### Changed

- The tracing subscriber primitives live in the new `r2e-tracing` crate
  (re-exported as `r2e_core::r2e_tracing`); `r2e-core` no longer depends on
  `tracing-subscriber` directly.
- An invalid tracing filter (`tracing.filter`) no longer panics the install:
  the subscriber is installed with `info` and the parse error is logged at
  ERROR through it. An invalid `tracing:` section installs the built-in
  defaults and logs one ERROR.
- With `ansi` unset, console colours are on only when stdout is a terminal
  (piped or collected logs no longer carry escape codes).
- A subscriber installed before `build_state()` by someone else wins as
  before, but contributed layers are no longer silently lost: one WARN says
  they were ignored (`tracing.enabled: false` silences it).

### Added

- `AppBuilder::tracing_layer(layer)` and `PluginSetupContext::tracing_layer(layer)`:
  contribute any `Layer<Registry> + Send + Sync + 'static` to the subscriber
  `build_state()` installs.
- `tracing.enabled` (default `true`; `false` installs nothing and drops the
  boot-log buffer — the app owns the subscriber) and `tracing.console`
  (default `true`; `false` keeps only the contributed layers).
- `tracing.json.*` keys (`JsonLogConfig`): `flatten`, `message-key`,
  `current-span`, `span-list` — with `tracing.format: json` and
  `flatten: true` the console writes flat JSON lines (VictoriaLogs:
  `message-key: _msg`).
- Boot-log buffer: `launch` / `launch_with` call `capture_boot_logs()` before
  `App::setup`, so INFO+ events logged before the install (setup, config
  loading, plugin setup) are replayed through the real subscriber; a boot
  that fails before the install writes them to stderr ahead of the error
  report.
- Re-exported at the crate root: `Suppress`, `LogFields`, `BoxedLayer`,
  `TracingOptions`, `JsonOptions`, `JsonLogConfig`, `capture_boot_logs`,
  `BootLogs`, `installed`, `AlreadyInstalled`.
- `SerdeConfig<T>`: load any `T: serde::Deserialize + Clone` as a typed config
  section without `#[derive(ConfigProperties)]` — root (`load_config`),
  `provide_config`, plugin `type Config` or `#[config(section)]` field. `T` is
  registered as a bean next to the wrapper. Serde errors name the r2e key of
  the offending value (`app.engines.1.weight`). In exchange for full serde
  shapes it has no aggregated missing-key report and no `PropertyMeta` (#1180).
- `R2eConfig::tree(prefix)`: rebuild a nested `ConfigValue` subtree from the
  flat keys, so `R2E_*` and `override_config_value` overrides of indexed keys
  are visible (#1180).
- `deserialize_value` (and so `#[derive(FromConfigValue)]`) now deserializes
  straight from the `ConfigValue` instead of going through `serde_json`, and
  coerces strings on typed hints with the `FromConfigValue` rules
  (`"8080"` → `u16`, `"yes"` → `bool`). Env overrides now bind to non-string
  fields of serde-backed config types (#1180).

### Fixed

- Apps booted by `TestApp` install the subscriber from the **test** profile
  (`application-test.yaml`), like the rest of their config — the macros used
  to install it from the default profile before the app was built.
- Logs emitted before the subscriber existed (`App::setup`, config loading,
  plugin `setup`) are no longer lost: they are buffered and replayed, or
  written to stderr when the boot fails first.

### Changed

- Built against `r2e-macros` 0.9.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.9.0/r2e-macros/CHANGELOG.md)).

## [0.8.0] - 2026-10-25

### Breaking

- The HTTP surface is `r2e_core::http::Routes<S>` (R2E's newtype) instead of
  `axum::Router<S>`: `AppBuilder::build()`, `Controller::routes`,
  `merge_router` / `register_routes` / `with_layer_fn`, plugin `add_layer` /
  `wrap_router` / `RoutesContext::register_routes`, `PreparedApp::routes()` /
  `routes_mut()` (were `router[_mut]`), `RunningApp::routes()`,
  `BootableApp::into_routes[_with_consumers]()` (were `into_router…`). The
  prelude exports `Routes` and `middleware::Next`, no longer `Router` /
  `from_fn`. `#[middleware(f, state)]` functions take the controller core as a
  plain leading `Arc<Self>` argument instead of `State<Arc<Self>>`. Built-in
  handlers (`/health`, request-id) use the new handler shape. Migration:
  `docs/migration/routes-newtype.md` (`plans/axum-containment-roadmap.md`,
  phase C).

### Fixed

- `dev-reload`: the dev headers middleware no longer rewrites `Connection` to
  `close` on a `101 Switching Protocols` response, which broke every `#[ws]`
  upgrade under `r2e dev` (the `ws` + `dev-reload` combination was not covered
  by CI; `cargo test -p r2e-core --all-features --test runtime` now exercises it).

### Changed

- `r2e-core` no longer depends on `tower-http`: `Cors`, `SecureHeaders` and
  `NormalizePath` reach it through `r2e_http::layers`, re-exported as
  `r2e_core::http::layers`. `runtime::layers::default_cors` /
  `normalize_path_router` (and the crate-root `default_cors`) are now
  re-exports of the `r2e-http` functions — same paths, same types. Apps that
  used `tower_http::timeout::TimeoutLayer` in `#[layer(..)]` /
  `.with_layer(..)` can drop their own `tower-http` dependency and write
  `r2e::http::layers::timeout::TimeoutLayer` (`plans/axum-containment-roadmap.md`,
  phase B).
- The single-listener `run()`, each sharded worker and `Running::serve_tracked`
  serve through `r2e_http::server::serve` instead of each assembling
  `into_make_service_with_connect_info` + `ListenerExt::tap_io` + `axum::serve`
  by hand. No behaviour change; `r2e_core::http::server` re-exports the module
  (`plans/axum-containment-roadmap.md`, phase A).

- Built against `r2e-http` 0.7.0 — its breaking changes surface through this crate's re-exports (see [`r2e-http/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-http-v0.7.0/r2e-http/CHANGELOG.md)).
- Built against `r2e-macros` 0.8.0 — its breaking changes surface through this crate's re-exports (see [`r2e-macros/CHANGELOG.md`](https://github.com/Plawn/r2e/blob/r2e-macros-v0.8.0/r2e-macros/CHANGELOG.md)).

## [0.7.2] - 2026-10-24

### Changed

- No library change. The `controller` test target gains coverage for the
  `#[derive(Params)]` last-argument metadata (#1170) and for controller-level
  `#[middleware]` / `#[layer]` (#1074); the crate is re-cut so the published
  source matches the tagged tree (a release leaves nothing behind).

## [0.7.1] - 2026-10-15

### Fixed

- Requires `r2e-macros` 0.7.0, the first published macro crate whose
  `#[routes]` codegen matches the unboxed `__maybe_validate` of 0.7.0: 0.7.0
  resolved against `r2e-macros` 0.6.0 from crates.io, and every handler with
  validation failed to compile (`E0614`). No API change (#1092).

## [0.7.0] - 2026-10-12

### Breaking

- `Rejection` shrinks from 304 to 56 bytes (#1086): `details`, `headers` and
  the opaque response now live in a lazily allocated block, so
  `Result<T, Rejection>` and an envelope `enum E { Rejected(Rejection), … }`
  pass clippy's `result_large_err` / `large_enum_variant` without an
  `#[allow]`, in the framework and in applications. `kind`, `status`,
  `message` and `source` stay public fields. Read the cold members through
  `details()` / `take_details()` and `headers()` / `headers_mut()` /
  `take_headers()`; the `.details(value)` builder is now `.with_details(value)`
  (`details()` is the reader). `__maybe_validate` returns an unboxed
  `Result<(), Rejection>`. Migration: `docs/migration/rejection-layout.md`.
