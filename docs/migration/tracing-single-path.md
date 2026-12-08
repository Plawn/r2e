# Migration: one tracing path through the builder (r2e-core 0.9)

R2E used to have several ways to install the process-global `tracing`
subscriber — the entry-point macros (`app_main!`, `launch!`, `#[r2e::main]`,
`#[r2e::test]`, `#[r2e::test_suite]`), the `Tracing` / `ConfiguredTracing`
plugins, `init_tracing*`, `ensure_tracing_installed` — plus process-global
registries to extend it after the fact (`contribute_layer`, `suppress_error`,
`add_enricher`, `set_console_factory`). Whichever ran first won, silently.

Now there is **one** path: `build_state()` installs the subscriber, first
thing, from the loaded `tracing:` section plus every layer contributed with
`.tracing_layer(..)` before it. Everything the old entry points and registries
did is either automatic or a `tracing:` key or a layer.

Every leftover use of the old API **fails to build** with an error naming this
page (`r2e-compile-tests/cases/tracing/fail/*.rs` pin those diagnostics). Most
apps only delete lines.

## What changed

| Old | New |
|---|---|
| `app_main!(App, tracing = false)` / `launch!(App, tracing = false)` | `tracing.enabled: false` in `application.yaml` (or `R2E_TRACING_ENABLED=false`) |
| `#[r2e::main(tracing = …)]`, `#[r2e::test(tracing = …)]`, `#[r2e::test_suite(tracing = …)]` | delete the argument; `#[r2e::main]` / `#[r2e::test]` now only build the runtime (like `#[tokio::main]`) |
| `LaunchOptions { tracing, .. }` | gone: `LaunchOptions` has no field left (`#[non_exhaustive]`, `LaunchOptions::default()`) |
| `.plugin(Tracing)` / `.plugin(Tracing::from_config(&cfg))` / `.plugin(Tracing::configured(cfg))` / `.plugin(ConfiguredTracing(cfg))` | delete: `build_state()` installs from the `tracing:` section |
| `init_tracing()` / `init_tracing_from_config()` / `init_tracing_with_config(&cfg)` / `try_init_tracing_with_config(&cfg)` | delete in an app (`launch` / `TestApp::boot` + `build_state()` cover it); a test **without** an app that wants logs calls `r2e::r2e_tracing::install(&TracingOptions::default(), vec![])` |
| `ensure_tracing_installed()` (in a plugin) | delete; contribute layers with `ctx.tracing_layer(..)` in `setup` |
| `contribute_layer(Box::new(layer))` | `.tracing_layer(layer)` on the `AppBuilder`, or `ctx.tracing_layer(layer)` on `PluginSetupContext` — **before** `build_state()` |
| `suppress_error(target, message)` / `suppress(NoiseRule { .. })` / `NoiseFilter` / `is_suppressed` | `.tracing_layer(Suppress::error(target, message))` (or `Suppress::new(level, target, message)`) |
| `add_enricher(Box<dyn FieldEnricher>)` / `EnrichContext` | a layer that inserts `LogFields` on a span (`on_new_span` / `on_enter`); the console prints them on every line inside it |
| `set_console_factory(|opts| my_layer)` | `tracing.console: false` + `.tracing_layer(my_layer)` |
| `late_layers()` / `LateLayers` / `NotWired` on a hand-built `Registry` | `tracing.enabled: false` + add the layers you want (incl. `Suppress`) to your own `Registry` |
| `SubscriberAlreadyInstalled` | `AlreadyInstalled` (from `r2e-tracing`, re-exported) |
| `resolve_tracing_options()` / `tracing_options_of(&cfg)` | `TracingOptions::from(&TracingConfig)`; `installed()` returns what was installed |
| `TracingConfig { .. }` literal | `TracingConfig` is `#[non_exhaustive]`: `TracingConfig::default()` + `with_*`, or bind it from YAML |
| `TracingOptions` → `TracingConfig` conversion | gone; only `From<&TracingConfig> for TracingOptions` remains |
| `JsonLogConfig` read next to `TracingConfig` | a nested field: `TracingConfig.json` (`tracing.json.*`, unchanged keys) |
| `observability.tracing.filter` / `.format` / `.ansi` / … | top-level `tracing.*` (a leftover key is ignored and reported by one ERROR at boot) |
| `ObservabilityConfig::with_log_format` / `with_tracing_config`, `tracing_setup::TraceIdFormat` | deleted: `tracing.*` configures the console; `OtelIds` writes `trace_id` / `span_id` |
| `use r2e::prelude::ConfiguredTracing` | removed from the prelude |

New: `AppBuilder::tracing_layer`, `PluginSetupContext::tracing_layer`,
`tracing.enabled`, `tracing.console`, and the boot-log buffer (below).
Re-exported at the `r2e` / `r2e_core` root: `Suppress`, `LogFields`,
`BoxedLayer`, `TracingOptions`, `JsonOptions`, `LogFormat`, `SpanEvents`,
`TracingConfig`, `JsonLogConfig`, `capture_boot_logs`, `BootLogs`,
`installed`, `AlreadyInstalled`, and the crate itself as `r2e::r2e_tracing`.

### Default values that changed

The keys kept their names, and most defaults did not move. Compared with the
subscriber r2e-core 0.7/0.8 installed (r2e 0.8/0.9: `init_tracing*`, and
`r2e-observability`'s `init_tracing` when it owned the subscriber):

| Setting | r2e-core 0.7/0.8 (r2e 0.8/0.9) | r2e-core 0.9 (r2e 0.10) |
|---|---|---|
| `tracing.ansi` unset | colours always on (`true`) | on only when stdout is a terminal — piped / collected logs carry no escape codes; set `ansi: true` to force them |
| invalid `tracing.filter` (with `RUST_LOG` unset) | the entry point's install **panicked** (`Observability`'s subscriber skipped the invalid directives silently) | falls back to `info`, one ERROR names the directive |
| invalid `tracing:` section (a wrong type, an unknown enum value) | built-in defaults + one WARN | built-in defaults + one ERROR |

Unchanged: `filter: info`, `format: pretty`, `span-events: close`,
`target: true`, `level: true`, `thread-ids` / `thread-names` / `file` /
`line-number: false`, nested JSON lines, and `RUST_LOG` winning over
`tracing.filter`. The install now logs one INFO line naming the effective
values and whether they came from the `tracing:` section or these defaults
(see [Boot logs](#boot-logs)).

## Step by step

1. **Entry point.** Remove every `tracing = …` argument (`app_main!`,
   `launch!`, `#[r2e::main]`, `#[r2e::test]`, `#[r2e::test_suite]`) and every
   `LaunchOptions { tracing: .. }`. If the argument was `false` because the app
   installs its own subscriber, see step 4.

2. **Plugins and calls.** Delete `.plugin(Tracing…)`, `ConfiguredTracing(..)`,
   `init_tracing*()` and `ensure_tracing_installed()`. Move the settings they
   carried to the `tracing:` section:

   ```yaml
   tracing:
     enabled: true          # false: R2E installs nothing (you own the subscriber)
     console: true          # false: no console layer; contributed layers still run
     filter: "info,my_app=debug"   # RUST_LOG wins when set
     format: json           # pretty | json (default pretty)
     target: true
     thread-ids: false
     thread-names: false
     file: false
     line-number: false
     level: true
     ansi: true             # unset: on only when stdout is a terminal
     span-events: close     # none | new | close | active | full (default close)
     json:
       flatten: true        # one flat object per line (VictoriaLogs / Loki)
       message-key: _msg    # default "message"
       current-span: true
       span-list: true
   ```

   Every key also binds from the environment (`R2E_TRACING_ENABLED=false`,
   `R2E_TRACING_FORMAT=json`, `R2E_TRACING_JSON_FLATTEN=true`). An invalid
   section does not abort the boot: the built-in defaults are installed and
   one ERROR names the problem.

3. **Extension points.** Turn each registry call into a layer contributed
   before `build_state()`:

   ```rust,ignore
   use r2e::prelude::*;
   use r2e::{LogFields, Suppress};

   // app code
   AppBuilder::new()
       .load_config::<()>()
       .tracing_layer(Suppress::error("some_dep::conn", "connection reset during shutdown"))
       .tracing_layer(RegionFields)          // writes LogFields on spans
       .build_state()
       .await;

   // plugin code
   impl Plugin for MyPlugin {
       // ...
       fn setup(&mut self, ctx: &mut PluginSetupContext) {
           ctx.tracing_layer(Suppress::error("noisy_lib", "harmless noise"));
       }
   }
   ```

   A field enricher becomes a layer writing `LogFields` (closest span wins on
   a key collision):

   ```rust,ignore
   use r2e::r2e_tracing::tracing_subscriber::{layer::Context, registry::LookupSpan, Layer};

   struct RegionFields;

   impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for RegionFields {
       fn on_new_span(&self, _: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: Context<'_, S>) {
           if let Some(span) = ctx.span(id) {
               let mut fields = LogFields::new();
               fields.insert("region", "eu-west-1");
               span.extensions_mut().insert(fields);
           }
       }
   }
   ```

   A custom console (formerly `set_console_factory`): set
   `tracing.console: false` and contribute your `fmt` layer —
   `.tracing_layer(fmt::layer().compact())`. The global filter still applies
   to it.

4. **Own subscriber.** An app that builds its own `tracing_subscriber`
   stack sets `tracing.enabled: false`. R2E then installs nothing, drops the
   boot-log buffer, and ignores contributed layers — add the ones you need
   (`Suppress`, `r2e_mcp::rmcp_noise()`,
   `r2e_observability::tracing_setup::otel_layer()` + `OtelIds`, …) to your
   own `Registry` directly.

## The foreign-subscriber rule

The global subscriber is one-shot. If something installs one **before**
`build_state()` (the app's `main`, a library, a test harness) and
`tracing.enabled` is not `false`:

- that subscriber wins and keeps receiving every event;
- the layers contributed with `.tracing_layer(..)` are dropped, and
  `build_state()` logs **one WARN** naming how many, who contributed them
  (`app: 1, McpServer: 2`) and the two ways out: let `build_state()` install
  the subscriber (`r2e::capture_boot_logs()` first in `main` keeps the
  bootstrap logs), or keep yours, add each contributor's layers to it
  yourself and set `tracing.enabled: false`;
- `r2e::installed()` returns `None` (R2E installed nothing).

A **second** `build_state()` in a process where R2E already installed (a
second `TestApp::boot`, dev-reload cycles 2+) keeps the first subscriber;
its contributed layers are dropped with one DEBUG line. The
`Observability` OTel layer is unaffected: it always exports through the latest
provider.

## Boot logs

The subscriber is only known once `build_state()` has read `tracing:` and
every plugin has contributed — after `App::setup` and config loading have
already logged. `r2e::launch` / `app_main!` / `TestApp::boot` therefore call
`capture_boot_logs()` first: a forwarder buffers what is logged before the
install and replays it through the real subscriber once installed. Limits:

- **What is buffered follows `RUST_LOG`**, read when the capture starts (full
  directive syntax: `RUST_LOG=info,my_app=debug` keeps `my_app`'s DEBUG lines
  without hyper's). Unset or invalid: INFO and above. `tracing.filter` is not
  loaded yet at that point, so it only applies at the replay — every replayed
  line still goes through the installed filter, which never prints a line it
  rejects. Span-scoped directives (`[span]=debug`) buffer nothing extra.
- **No spans**: a replayed event has no parent span (no `LogFields` either)
  and keeps at most 32 fields.
- **Replay timestamps**: replayed lines are timestamped at replay time, not
  emission time. The gap is `App::setup` + plugin `setup`, typically
  milliseconds — but a boot that waits on an upstream with multi-second
  retries in `setup` shows every line of that wait stamped at the install.
  This is an accepted limitation for now. Waits placed after the install —
  after `build_state()` (bean constructors, producers and `#[post_construct]`
  run there, after it installed) or in an `#[on_start]` hook — log live with
  their real timestamps.
- **Bounded at 1024 events**; the overflow is counted and reported by one WARN
  after the replay.
- If the boot fails **before** the install (config unreadable, …), dropping
  the `BootLogs` handle writes the buffered lines to stderr, ahead of the boot
  error report.
- A hand-written `main` that calls `build_state()` without `launch` gets no
  buffer: what it logs before `build_state()` goes nowhere, and
  `build_state()` says so with one WARN (below).

Every install is summarised by **one INFO line** naming the effective options
and where they came from — `source=config` when the loaded configuration has
any `tracing.*` key (YAML or `R2E_TRACING_*`), `source=defaults` otherwise;
the filter is marked `(RUST_LOG)` when `RUST_LOG` overrides `tracing.filter`:

```text
INFO r2e_core::runtime::tracing: r2e: tracing installed: format=pretty filter="info" ansi=auto:off span_events=close source=defaults
```

### Hand-written `main` / proxy that logs before building the app

`#[r2e::main]` only builds the runtime. A `main` that logs, waits on an
upstream, then builds the app by hand has no boot-log capture, so everything
before `build_state()` is dropped:

```rust,ignore
#[r2e::main]
async fn main() {
    tracing::warn!("UPSTREAM_URL unset, using the default");  // dropped
    wait_upstream().await;                                    // its retry logs: dropped
    tracing::info!("Starting");                               // dropped
    AppBuilder::new()
        .load_config::<()>()
        .build_state()   // installs here; logs one WARN:
        .await           // "r2e: no boot-log capture was active: anything logged
        // ...           //  before build_state() was dropped. …"
        .serve_auto()
        .await
        .unwrap();
}
```

**Recommended:** move the env reads and upstream waits to `App::setup` and
let `launch` drive the boot — it captures first, so they are replayed through
the real subscriber:

```rust,ignore
pub struct Proxy;

impl App for Proxy {
    type Env = Upstream;

    async fn setup() -> Result<Upstream, BootError> {
        tracing::warn!("UPSTREAM_URL unset, using the default");  // buffered, replayed
        let upstream = wait_upstream().await;                     // buffered, replayed
        tracing::info!("Starting");
        Ok(upstream)
    }

    async fn build(b: AppBuilder, upstream: Upstream) -> Result<impl BootableApp, BootError> {
        Ok(b.provide(upstream).load_config::<()>().try_build_state().await?)
    }
}

r2e::app_main!(Proxy);   // generates main: capture, setup, build, serve
```

**Minimal alternative:** keep the hand-written `main` and capture first —
one line, as the first statement:

```rust,ignore
#[r2e::main]
async fn main() {
    let _boot = r2e::capture_boot_logs();   // buffer until build_state() installs
    tracing::warn!("UPSTREAM_URL unset, using the default");  // replayed
    // ... unchanged
}
```

Keep `_boot` alive until `build_state()` returns: if the boot fails before
the install, dropping it writes the buffered lines to stderr ahead of the
error.

## Tests

- `#[r2e::test]` / `#[r2e::test_suite]` no longer install anything. A test
  that boots the app (`TestApp::boot`, `#[r2e::test(app = ..)]`) gets the
  subscriber from the **test** profile (`application-test.yaml`), like any
  other config.
- A test **without** an app that wants log output installs it once:

  ```rust,ignore
  let _ = r2e::r2e_tracing::install(&r2e::TracingOptions::default(), vec![]);
  ```

- Quiet a whole test binary with `tracing: { enabled: false }` in
  `application-test.yaml`.
- Asserting on log lines: install a capturing layer with
  `tracing::subscriber::set_default(Registry::default().with(capture).with(Suppress::error(..)))`
  in the test (thread-local, no global state), or contribute it with
  `AppBuilder::tracing_layer` in a test binary of its own (the global
  subscriber is one-shot per process).

## Recipe: an app that had its own JSON subscriber

Before — the entry point opted out and `main` built a flat-JSON stack for
VictoriaLogs:

```rust,ignore
r2e::app_main!(MyApp, tracing = false);
// App::setup: my_logging::init_json_subscriber("info")?;
```

After — delete both lines' worth of code and configure it:

```rust,ignore
r2e::app_main!(MyApp);
```

```yaml
tracing:
  format: json
  filter: "info"
  json:
    flatten: true
    message-key: _msg
```

A field the custom formatter added on every line (service name, region)
becomes a `LogFields` layer contributed with `.tracing_layer(..)`; a dropped
noisy event becomes a `Suppress`.
