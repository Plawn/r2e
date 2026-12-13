# Beans & Dependency Injection (r2e-core, r2e-macros)

## Three bean traits

| Trait | Constructor | Registration | Use case |
|-------|-----------|-------------|----------|
| `Bean` | `fn build(ctx) -> Result<Self, Self::Error>` (sync) | `.register::<T>()` | Simple services |
| `AsyncBean` | `async fn build(ctx) -> Result<Self, Self::Error>` | `.register::<T>()` | Services needing async init |
| `Producer` | `async fn produce(ctx) -> Result<Output, Self::Error>` | `.register::<P>()` | Types you don't own (pools, clients) |

All three kinds register through the single unified `.register::<T>()` method — the type implements `Registrable`, which `#[bean]`, `#[derive(Bean)]`, and `#[producer]` emit automatically. `#[bean]` picks sync vs async `Bean`/`AsyncBean` for you; `#[producer]` registers the producer's **output** type.

All three traits have an associated `type Deps` that declares their dependencies as a type-level list. **This is auto-generated** by the `#[bean]`, `#[derive(Bean)]`, and `#[producer]` macros — you never write `Deps` manually. For manual trait impls without dependencies, use `type Deps = TNil;`.

### Fallible construction — `type Error`

All three traits also carry `type Error: Into<BootError>`, where
`BootError = Box<dyn std::error::Error + Send + Sync + 'static>`. The bean type
is unchanged by it: a `Producer` with `Output = SqlitePool` and
`Error = sqlx::Error` registers `SqlitePool`, and dependents inject
`SqlitePool` — the error never contaminates the graph's type.

The macros derive it from the constructor's return type: `-> Self` / `-> T`
gives `type Error = std::convert::Infallible` (and the body is wrapped in `Ok`),
`-> Result<Self, E>` / `-> Result<T, E>` gives `type Error = E`. Only a literal
two-argument `Result<_, _>` is recognised (any path spelling — `Result<T, E>`,
`std::result::Result<T, E>`); a single-argument alias (`-> anyhow::Result<Self>`)
is **not**, and the two macros diverge on it: `#[bean]` sees no constructor at
all and fails to compile ("requires a constructor — a static method returning
`Self` or `Result<Self, E>`"), while `#[producer]` takes it at face value and
registers a bean of type `anyhow::Result<Self>`. Spell the error out. Nesting is
not unwrapped either: `Result<Option<T>, E>` registers `Option<T>` with
`Error = E`, and `Option<Result<T, E>>` registers the whole `Option<..>`
infallibly. `type Error` is a **required** associated type on hand-written
impls (`associated_type_defaults` is unstable, so there is no `Infallible`
default); write `type Error = std::convert::Infallible;` for an infallible one.

A failure aborts the build at that node: the factory maps it to
`BeanError::BeanBuild { bean: type_name::<T>(), module, source }`, rendered as
`Bean '<type>' failed to build: <error>` (`Bean '<type>' (provided by module
'<M>') failed to build: <error>` when a feature module registered the bean —
`module: Some("<M>")`) with the original error preserved as `source()`. `try_build_state()` returns it; `build_state()` panics with it.
Everything constructed earlier in that cycle is dropped as `construct_beans_in_order`
unwinds — which is the point of returning an error rather than calling
`process::exit` from a constructor.

An eager constructor that declares a lazy dependency triggers its first use
during boot. The registry includes the entire required chain in the same
topological sort, so cycles and constructor failures use the usual boot errors.
Other `#[bean(lazy)]` registrations stay deferred. A lookup through
`BeanContext::get` has no error channel, so an `Err` on first lookup panics
with the same `Bean '<type>' failed to build:` message. An unused slot stores
only its factory and takes a context snapshot on first access.

**`build_state` is async and takes NO type arguments** — it must be `.await`ed because the bean graph may contain async beans or producers. The state type is **inferred**: it is the builder's provision list `P` (everything you `.provide()`/`.register()`) materialized as a type-level HList. You never write a state struct. Call `.build_state().await` directly; `.try_build_state().await` is the non-panicking (`Result`) variant.

```rust
let app = AppBuilder::new()
    .load_config::<RootConfig>()
    .provide(event_bus)
    .provide(pool)
    .register::<UserService>();

let built = app.build_state().await;   // no turbofish, no state struct
```

**recursion_limit** — the HList access machinery recurses once per provision. Apps with more than ~127 provisions need `#![recursion_limit = "512"]` in each crate root (`main.rs` and `lib.rs` when both exist); below that the default limit is fine. `r2e doctor` warns as the bean count approaches the threshold.

## `#[bean]` attribute macro

Auto-detects sync vs async constructors:

```rust
// Sync → generates `impl Bean`
#[bean]
impl UserService {
    fn new(event_bus: LocalEventBus) -> Self { Self { event_bus } }
}

// Async → generates `impl AsyncBean`
#[bean]
impl MyAsyncService {
    async fn new(pool: SqlitePool) -> Self { /* ... */ Self { pool } }
}
```

### Async constructor futures are not `Send`

`AsyncBean::build` and `Producer::produce` (and `Plugin::build`) return
`impl Future<Output = _> + '_` with **no** `+ Send` bound. The graph is resolved
by `BeanRegistry::resolve` inside `build_state()`, awaited in place on the boot
thread; no boot path (`serve`/`serve_auto`, `build_with_consumers`,
`TestApp::boot`, `r2e::launch`, dev-reload, sharded serving) ever spawns the
construction future, and `Factory` in `beans/registry.rs` boxes it without
`Send` accordingly.

The bound used to be there and had to go: an auto-trait bound on an RPITIT is
checked for *all* lifetimes, which rejects ordinary sqlx bodies (a transaction
reborrowed into an `Acquire`/`Executor`-generic helper) with
`error: lifetime bound not satisfied` + `see issue #100013` — historically
rendered as "implementation of `Executor` is not general enough". Regression
guards: `r2e-compile-tests/cases/beans/pass/async_ctor_not_send.rs` and
`async_constructors_may_be_non_send` in `r2e-core/tests/di/async_beans.rs`.

The one construction future that leaves the boot thread is a **lazy** bean
resolved from a sharded worker (`di/lazy.rs`): the factory *closure* is
`Send + Sync` and is moved to a dedicated `r2e-lazy-bean` OS thread which enters
the control-plane runtime via `block_on`, so the future is created and polled on
that thread and never needs `Send`. Consequence: `rt::block_in_place` inside a
lazy constructor panics (it is not a runtime worker thread) — use
`rt::spawn_blocking`.

## `#[producer]` attribute macro

For free functions producing types you don't own:

```rust
#[producer]
async fn create_pool(#[config("app.db.url")] url: String) -> SqlitePool {
    SqlitePool::connect(&url).await.unwrap()
}
// Generates: struct CreatePool; impl Producer for CreatePool { type Output = SqlitePool; ... }
```

### `after(...)` — ordering-only dependency edges

A producer sometimes needs a bean to *exist* without reading it: a process-wide
instance guard, a migration runner, a registry something else must have
populated. That used to be spelled as an unused parameter
(`fn create_db(settings: X, _guard: InstanceGuard) -> Db`), which every reader
then has to be told is load-bearing — and which clippy/`unused` lints keep
pushing back on.

```rust
#[producer(after(InstanceGuard, Migrations))]
fn create_db(#[config("database.url")] url: String) -> Db { Db::open(&url) }
```

Each type listed joins `type Deps` and `dependencies()`, exactly like a
parameter: the graph builds it first, and a missing one is the usual boot
error. Nothing is bound in the function signature.

- Naming a type the producer **already takes as a parameter** is a compile
  error (it is already an edge). Case:
  `r2e-compile-tests/cases/beans/fail/producer_after_duplicates_param.rs`.
- `after()` with no types is a compile error.
- Composes with `start`: `#[producer(start, after(Migrations))]`.
- Parsed in `attrs/producer_attr.rs` (`ProducerArgs::after: Vec<syn::Type>`),
  appended to `dep_type_ids` / `dep_types` after the parameter loop. Tests:
  `r2e-core/tests/di/producer_attrs.rs` § 8.

### `Result` detection is textual

`#[producer]` splits a **literal** `Result<T, E>` return type into
`type Output = T` / `type Error = E` by matching tokens — it has no type
resolution. A one-argument alias (`anyhow::Result<T>`, `std::io::Result<T>`)
therefore does not look like a `Result` at all: it used to fall through to the
infallible arm and register the bean under the *alias* type with
`Error = Infallible`, so `#[inject] T` failed to resolve for reasons nothing in
the code pointed at. `reject_single_arg_result_alias`
(`r2e-macros/src/util/type_utils.rs`) now makes it a targeted compile error
asking for `Result<T, anyhow::Error>` (or `-> T`). Case:
`r2e-compile-tests/cases/beans/fail/producer_single_arg_result_alias.rs`.

### Attributes on the annotated function

`#[producer]` re-emits your function (it only strips `#[config]` /
`#[config_section]` / `#[live_config]` from the *parameters*), and it carries
**every attribute you wrote on it**: doc comments, `#[allow]` / `#[deny]`,
`#[inline]`, `#[deprecated]`, `#[must_use]`. `#[cfg]` needs no help — rustc
evaluates item-level `#[cfg]` before it invokes an attribute macro, in either
order, so a cfg'd-out producer never reaches the macro at all.

Two attributes the macro adds for you:

- **`#[allow(clippy::too_many_arguments)]`, always.** A producer takes one
  parameter per dependency, so a perfectly idiomatic producer with eight beans
  trips the lint at 8/7. It is emitted on the function *and* on the generated
  `impl Producer` block. Your own attributes are emitted after the macro's, so
  `#[warn(clippy::too_many_arguments)]` (or `#[deny]`) on the function still
  wins if you want the lint back for that one producer.
- **A doc comment on the generated struct.** `CreatePool` inherits the
  function's visibility, so a crate under `#![deny(missing_docs)]` would
  otherwise fail on an item it never wrote.

`#[deprecated]` lands on the **function**, so a direct call to `create_pool(...)`
warns, and the generated `produce()` does not (the `impl Producer` block carries
`#[allow(deprecated)]`). The generated `CreatePool` struct is a separate item and
is *not* deprecated, so `.register::<CreatePool>()` does **not** warn — deprecate
the bean type itself if you want the registration site to complain.

`unsafe fn` is rejected, not forwarded. The generated `Producer::produce` is a
safe method and the only caller, and the bean graph has no way to discharge an
`unsafe` contract it knows nothing about; forwarding it would be an E0133 and
adding an `unsafe { }` block would sign the contract on your behalf. Drop
`unsafe` from the signature and put the `unsafe { }` block (with its SAFETY
comment) inside the body. Same rule for a `#[bean]` constructor.

### Conditional availability via `Option<T>` (first-class bean type)

`Option<T>` is a distinct bean type: a producer that declares
`type Output = Option<T>` (and the `#[producer]` macro infers this from the
return type) registers `Option<T>` in the context, **always** — the slot is
guaranteed to exist. The value is whatever the producer body returns:
`Some(...)` or `None`.

Consumers inject `Option<T>` as a **hard** dependency (not a soft / fallible
lookup) — the graph guarantees the slot is present, and the consumer decides
how to behave based on the inner `Option`:

```rust
#[producer]
async fn create_llm_client(
    #[config("app.llm.api_key")] api_key: Option<String>,
) -> Option<Arc<LlmClient>> {
    let key = api_key?; // producer returns None → slot is Some/None
    Some(Arc::new(LlmClient::new(&key)))
}

#[bean]
impl ChatService {
    fn new(llm: Option<Arc<LlmClient>>) -> Self { Self { llm } }
    //              ^^^^^^^^^^^^^^^^^ hard dep on Option<Arc<LlmClient>>
}
```

Internally:

- `Producer::Output = Option<Arc<LlmClient>>` — registered under
  `TypeId::of::<Option<Arc<LlmClient>>>()`
- `ChatService::dependencies()` lists `Option<Arc<LlmClient>>` as a hard dep
- The topological sort orders `ChatService` after `CreateLlmClient`
- If you want a hard dep on the inner type instead (panic when absent),
  declare the param as `llm: Arc<LlmClient>` — but this still requires a
  producer that returns `Arc<LlmClient>` directly (not `Option<...>`).

**Conditional bean presence:** keep the slot in the provision list and let
the producer decide. A `#[producer] -> Option<T>` always registers the
`Option<T>` slot, so macro-derived consumers that declare `Option<T>` as a
dep always compile; the value reflects config/runtime state. This is the
blessed path — there is no `_when`-style builder method that skips
registration (those would leave the slot missing and break the compile-time
graph). For coarse `Self -> Self` toggles that do **not** change the
provision list (plugins, layers), use `.when(cond, |b| ...)` with the
`config_flag(key)` / `profile_is(profile)` helpers.

## Auto-registered config beans

When using `load_config::<RootConfig>()`, all `#[config(section)]` children in the root config are auto-registered as beans via `register_children`. This means beans can depend on nested config types directly:

```rust
#[bean]
impl SearchService {
    fn new(matching: MatchingConfig) -> Self {  // MatchingConfig from BeanContext (auto-registered)
        Self { matching }
    }
}
```

No manual `.provide()` or `#[config_section]` needed — `load_config` handles it.

## `#[derive(ProvideBundle)]` + `.provide_all(bundle)`

The `App::Env` case: `setup` builds a handful of process-lifetime resources,
and `build` then needs one `.provide(env.field)` line per field. The derive
makes the env struct itself the provision list — `.provide_all(env)` expands to
exactly that chain, in field order, so `P` grows per field and nothing about
registration semantics changes. Two field rules worth knowing:

- `Option<T>` is provided **as-is** (see the section right below — it is its own
  bean type), never unwrapped and never conditionally skipped: a compile-time
  provision list cannot depend on a runtime value.
- An `R2eConfig` field is applied as `.override_config(value)` instead of being
  provided as a bean, so `provide_all` belongs **before** `load_config`. At most
  one; the type is matched **textually** on the written path (an alias is not
  recognised).

Full design notes in `docs/claude/di-builder-refactor.md` § Registration API;
trait in `r2e-core/src/di/bundle.rs`, derive in
`r2e-macros/src/derives/provide_bundle_derive.rs`.

## `Option<T>` as a first-class bean type

`Option<T>` is a distinct bean type in the graph — its `TypeId` is
`TypeId::of::<Option<T>>()`, separate from `TypeId::of::<T>()`. There is no
"soft dependency" or fallible-lookup mechanism: injecting `Option<T>` is
a **hard** dependency on the `Option<T>` slot. A producer somewhere in the
graph must register it.

**Compile-time rules:**

| Dependency type | In `Deps` (type list) | In `dependencies()` | Resolution |
|---|---|---|---|
| `T` | Yes | Yes | `ctx.get::<T>()` — panics / `MissingDependency` if absent |
| `Option<T>` | **Yes** (keyed as `Option<T>`) | **Yes** | `ctx.get::<Option<T>>()` — the stored `Option` |

Both hard (`T`) and option-typed (`Option<T>`) deps are fully checked by
the compile-time graph and by the runtime `MissingDependency` error.

### Producer pattern (the blessed way)

The producer declares `type Output = Option<T>` (inferred from the return
type by `#[producer]`) and decides `Some` / `None` internally. The slot is
always registered — the value reflects the decision:

```rust
#[producer]
async fn create_cache(
    #[config("app.cache.enabled")] enabled: bool,
) -> Option<RedisCache> {
    if enabled {
        Some(RedisCache::connect().await)
    } else {
        None
    }
}
```

### In `#[bean]` constructor params

```rust
#[bean]
impl NotificationService {
    fn new(mailer: Mailer, cache: Option<RedisCache>) -> Self {
        Self { mailer, cache }
    }
}
// dependencies() = [Mailer, Option<RedisCache>] — both hard
```

### In `#[derive(Bean)]` fields

```rust
#[derive(Clone, Bean)]
struct MyService {
    #[inject] mailer: Mailer,
    #[inject] cache: Option<RedisCache>,
}
```

### In `#[producer]` params

```rust
#[producer]
async fn create_pool(metrics: Option<MetricsCollector>) -> SqlitePool {
    // metrics is Some/None based on what Option<MetricsCollector>'s producer returned
    SqlitePool::connect("sqlite::memory:").await.unwrap()
}
```

### In the inferred HList state

There is **no hand-written state struct** (`#[derive(BeanState)]` and the
`BeanState` trait were removed). The application state is the provision list
`P` — everything `.provide()`/`.register()` — materialized as a type-level
HList by `.build_state()`. An `Option<RedisCache>` provided by a
`#[producer] -> Option<RedisCache>` is simply one more slot in `P`.

The compile-time check still routes through `AllSatisfied`: a controller's
`#[inject]` field types (its `Controller::Deps`) must all be present in `P`, or
`register_controller` is a **compile error naming the missing type**. This is
the same guarantee the old `BeanState::Requires` list gave, now derived
automatically from the controller's fields instead of a manual struct.

### Conditional beans: always register, decide inside the producer

The blessed pattern for macro consumers is to always register a
`#[producer] -> Option<T>` and let it decide `Some`/`None` internally. The
slot stays in the provision list, so any consumer that depends on `Option<T>`
compiles; the value reflects config or runtime state:

```rust
// Slot always present, value reflects config
#[producer]
async fn create_cache(#[config("cache.enabled")] on: bool) -> Option<Cache> {
    on.then(Cache::new)
}

let app = AppBuilder::new()
    .register::<CreateCache>();            // always registered
app.build_state().await                    // state type inferred from P
```

## `#[config("key")]` in beans

Resolve values from `R2eConfig` instead of the bean graph:

```rust
// In #[bean] constructor params:
#[bean]
impl NotificationService {
    fn new(bus: LocalEventBus, #[config("notification.capacity")] capacity: i64) -> Self { ... }
}

// In #[derive(Bean)] fields:
#[derive(Clone, Bean)]
struct MyService {
    #[inject] event_bus: LocalEventBus,
    #[config("app.name")] name: String,
}
```

When `#[config]` is used, `R2eConfig` (see [configuration.md](./configuration.md)) is automatically added to the dependency list. Missing config keys panic with a message including the env var equivalent (e.g., `APP_DB_URL`).

## `#[live_config("key")]` and `#[producer(start)]`

Producer params can request a runtime-updatable config handle:

```rust
#[producer(start)]
async fn create_client(
    #[live_config("search.endpoint")] endpoint: LiveConfig<String>,
) -> SearchClient {
    SearchClient::connect(endpoint).await.unwrap()
}
```

(A database pool is the one live-config consumer you do **not** hand-roll: the
datasource plugin — `.plugin(SqlxDataSource::<sqlx::Postgres>::new())` — reads
`datasource.url` as a live value and hands back a rotating `DbPool`.)

`#[live_config("...")]` injects `LiveConfig<T>` from the automatically provided
`LiveConfigRegistry` bean, so `load_config` must have run before the producer is
resolved. Unlike `#[config]`, this is a live handle: providers can push runtime
updates through `ConfigUpdateSink`. The key is reported in the producer's
`config_keys()` with `ConfigKeyKind::Live` — never presence-validated at
startup (a live value may legitimately be absent at boot) and never
fingerprinted for dev-reload (freshness arrives by push, so rebuilding the
producer would be pointless churn).

The same attribute works as a **field** attribute, symmetric with
`#[config("key")]`, on `#[derive(Bean)]` / `#[derive(DecoratorBean)]` /
`#[derive(BackgroundService)]` structs, on `#[bean]` constructor params, and on
`#[controller]` structs:

```rust
#[derive(Clone, Bean)]
pub struct PricingService {
    #[live_config("pricing.multiplier")] multiplier: LiveConfig<f64>,
    #[config("app.name")] name: String,   // boot snapshot, unchanged
}

#[controller(path = "/pricing")]
pub struct PricingController {
    #[live_config("pricing.multiplier")] multiplier: LiveConfig<f64>,
}
```

Field resolution is app-scoped exactly like `#[config]` — the handle is built
once (at `build()` for beans, at `register_controller()` for controller cores),
not per request. Freshness comes from calling `get()`, not from re-resolving the
field. `LiveConfigRegistry` is added to the host's dependency list, so forgetting
`load_config` is a normal missing-bean error. Bean keys land in
`Bean::config_keys()`; controller keys land in
`<C as ContextConstruct>::config_keys()` — both with `ConfigKeyKind::Live`,
and neither is emitted into the controller's `validate_config` presence check.

### The two config freshness modes

Every config key a component declares is in exactly one of two modes, and
`config_keys()` records which:

| | Copied | Subscribed |
|---|---|---|
| Declared by | `#[config]`, `#[config_section]`, `config.get(…)` | `#[live_config]` |
| Field type | plain `T` / `Option<T>` | `LiveConfig<T>` |
| `ConfigKeyKind` | `Required` / `Optional` | `Live` |
| Presence-validated at startup | `Required` only | never |
| In the per-bean dev-reload fingerprint | yes | **no** |
| How a new value arrives | the holder is **rebuilt** | the value is **pushed** into the registry slot |

`config_keys()` entries are `(key, type_name, ConfigKeyKind)`;
`kind.is_required()` drives validation and `kind.is_fingerprinted()` (false
only for `Live`) drives rebuild invalidation. Note that `Optional` is a
*copied* kind — `required == false` is not the same thing as live, which is
why the kind is explicit rather than a boolean. Dev-reload details in
[dev-reload-config-semantics.md](./dev-reload-config-semantics.md).

`#[live_config]` cannot be combined with `#[config]`, `#[config_section]`, or
`#[inject]` on the same field (each is a different way to fill one slot), nor
stacked on a request-scoped `#[inject(identity)]` / `#[inject(request)]` field.

`#[producer(start)]` registers the produced output as a `ServiceComponent`.
After the bean graph is resolved, the service is started with the server
lifecycle and cancelled during graceful shutdown. The produced type must
implement `ServiceComponent`; otherwise registration fails to compile.

## `#[consumer]` on beans

Beans can declare event consumers using the same `#[consumer(bus = "field")]` syntax as controllers:

```rust
#[derive(Clone)]
pub struct NotificationService {
    event_bus: LocalEventBus,
    mailer: Mailer,
}

#[bean]
impl NotificationService {
    pub fn new(event_bus: LocalEventBus, mailer: Mailer) -> Self {
        Self { event_bus, mailer }
    }

    #[consumer(bus = "event_bus")]
    async fn on_user_created(&self, event: Arc<UserCreatedEvent>) {
        self.mailer.send_welcome(&event.email).await;
    }
}
```

When `#[consumer]` methods are present, the `#[bean]` macro generates an `EventSubscriber` impl plus an `after_register` hook calling `BeanRegistry::register_event_subscriber::<Self>()`, so `.register::<NotificationService>()` alone is enough — same auto-collection as `#[scheduled]`. `build_state()` queues the subscription as a consumer registration, run at server startup (`serve` / `build_with_consumers`), the same point controller `#[consumer]` methods subscribe. There is no explicit registration call (`register_subscriber` was removed). A bean deposited via `.provide(instance)` does NOT auto-subscribe (no `after_register` runs — mirror of `#[scheduled]`): register the type instead, or wire it manually with `add_consumer_registration`.

Multiple buses of different types are supported — each `#[consumer]` references a different field by name.

Both consumer kinds are supported, classified by return type (same rule as controllers):
- **fan-out subscriber** — `-> ()` or `-> Result<(), E>` — wired via `EventBus::subscribe`.
- **request-reply responder** — any other return type — wired via `EventBus::respond`; the method's return value IS the reply. Responders take a single handler, so they reject the fan-out options (`topic`/`deserializer`/`filter`/`retry`/`dlq`).

## `#[scheduled]` on beans

Beans declare scheduled tasks with the same `#[scheduled]` attribute as controllers (`every`/`cron`, `initial_delay`, `name`, `overlap`, `skip_if` — same parser, same compile-time cron validation; a `skip_if` predicate is a plain `&self -> bool` method, sync or async, in the same impl block):

```rust
#[derive(Clone)]
pub struct CleanupService {
    pool: SqlitePool,
}

#[bean]
impl CleanupService {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    #[scheduled(every = "5m")]
    async fn purge_stale(&self) {
        // periodic work; sync methods and `-> Result<(), E>` also supported
    }
}
```

**Registration is automatic** (same auto-collection as `#[consumer]`): `#[bean]` generates a `ScheduledSource` impl plus an `after_register` hook calling `BeanRegistry::register_scheduled_source::<Self>()`, so `.register::<CleanupService>()` alone is enough. `build_state()` runs the hooks against the resolved graph and hands the type-erased task defs to the scheduler's `TaskRegistryHandle` (same `ScheduledTaskMarker` pipeline as controller tasks — the `Executor` + `Scheduler` plugins must be installed before `build_state()`, otherwise a warning naming the bean is logged and the tasks are dropped).

Semantics shared with controller `#[scheduled]`:
- Default task name `<Type>_<method>`; ticks run as pool jobs, visible in `ScheduledJobInfo`.
- Each task captures a clone of the bean; the hook reads the bean by type from the resolved graph, so a pinned test override is the instance the tasks run against (same rule as `#[post_construct]`).

The generated impl references `r2e_scheduler` types, so the app needs the `scheduler` facade feature (same requirement as controller `#[scheduled]`); without it, the error is a raw "cannot find `r2e_scheduler`" pointing at the `#[bean]` impl.

Divergences:
- `#[intercept]` on a bean scheduled method is supported (W10 phase 2 — see below).
- `#[bean(lazy)]` + `#[scheduled]` is a compile error (like `#[consumer]` and `#[post_construct]`).
- `#[scheduled]` + `#[consumer]` on the same method is a compile error.

## Bean-level decorators — `#[intercept]` on `#[scheduled]`/`#[consumer]` (W10 phase 2)

`#[scheduled]` and `#[consumer]` methods in a `#[bean]` impl accept
`#[intercept(...)]`, plus an **impl-level** `#[intercept(...)]` that applies to
*every* scheduled+consumer method (running BEFORE method-level interceptors,
same order convention as controller-level interceptors). Interceptors are the
same `DecoratorSpec` values used on controllers (`SelfBuilt` like
`Logged::info()`, or bean-reading `#[derive(DecoratorBean)]` specs), built
**once** at registration from the resolved graph, and their `Deps` are folded
into the bean's registration deps (a missing bean is a compile error at
`.register::<T>()`, exactly like a constructor dep).

This needs per-instance storage (so **direct in-code calls** self-intercept
too, Quarkus-style — `self.tick().await` and `injected_bean.tick().await` run
the chain), so **`#[bean]` must also annotate the struct**:

```rust
#[bean]                       // struct form: injects the hidden decorator slot
#[derive(Clone)]
pub struct CleanupService {
    ticks: Arc<AtomicUsize>,
}

#[bean]                       // impl form
#[intercept(Logged::info())]  // impl-level: wraps every scheduled/consumer method
impl CleanupService {
    pub fn new(ticks: Arc<AtomicUsize>) -> Self {
        Self { ticks }        // literal auto-rewritten to init the hidden slot
    }

    #[scheduled(every = "5m")]
    #[intercept(AuditTick::spec("purge"))]   // method-level, runs after impl-level
    async fn purge(&self) { /* ... */ }

    #[consumer(bus = "bus")]
    #[intercept(AuditTick::spec("evt"))]
    async fn on_event(&self, e: Arc<MyEvent>) -> Reply { /* responder + interceptor */ }
}
```

How it works:
- `#[bean]` on the **struct** injects a hidden `pub #[doc(hidden)] __r2e_decos: SharedDecoSlot` field and an `impl HasDecoSlot`. The generated wrappers reach the slot only through `HasDecoSlot`, so forgetting the struct attribute yields a clear "add `#[bean]` on `struct …`" diagnostic (plus an unavoidable secondary error on the constructor literal).
- **Clone-sharing:** unlike a controller core's `DecoSlot` (which clones empty), `SharedDecoSlot` **shares** its storage across clones. Beans are cloned by value everywhere (`ctx.get::<T>()`, constructor injection into dependents) — *before* the slot is filled — so a fill through any clone is seen by all. The fill runs once during `build_state()` (from the resolved graph, before `#[post_construct]`).
- Each intercepted method splits into a hidden `__r2e_bean_<fn>_inner` + a dispatch wrapper that runs the chain when the slot is filled and calls the bare inner otherwise (an unregistered bean — e.g. a hand-built test instance — runs undecorated). A **sync** `#[scheduled]` method with interceptors is **promoted to `async fn`** (the chain must be awaited) — call it with `.await`.
- **Override skip:** pinning the bean itself (`override_bean`) skips its registration, so the slot is never filled and its methods run undecorated (same as a skipped `#[scheduled]`/`#[post_construct]`). Two explicit opt-ins re-enable decoration for instances that bypass normal registration (the default above is unchanged):
  - `instance.decorate(ctx)` (the `Decorate` extension trait, blanket-impl'd over `BeanDecoFill`; **not** in the prelude — `use r2e::Decorate`) fills a **hand-built** instance's slot from a resolved `BeanContext`. Idempotent (`OnceLock` first-wins); clones taken after it share the fill. E.g. `let svc = CleanupService::new(stub); svc.decorate(app.bean_context()); svc.purge().await`.
  - `.override_bean_decorated(instance)` (builder sibling of `override_bean`) pins the instance AND queues its deco fill, so `build_state()` decorates it from the final graph. It re-enables **decoration only** — the pin's dropped `#[scheduled]` tasks stay dropped and `#[post_construct]` stays skipped. The canonical test pattern when you want the interceptors to stay active is to **pin the dependencies, not the decorated bean**: `override_bean(fake_mailer)` and let the graph build the intercepted bean with the fakes injected — full registration, filled slot, decorated methods.

Known limitation (accepted): struct literals of the bean type **outside** the
`#[bean]` impl block (test mocks, helpers) are not rewritten and fail with
E0063 `missing field __r2e_decos`. The field is `pub` + `#[doc(hidden)]`, so
such code can initialize it explicitly (`__r2e_decos: Default::default()`) as
an escape hatch. Conversely, annotating the struct with `#[bean]` but writing
*no* intercept sites means the impl-block constructor literal is not rewritten
→ E0063 on your own literal (fail-loud, documented).

Rejected: `#[intercept]` on a plain bean method (neither `#[scheduled]` nor
`#[consumer]`) is a compile error — there is no dispatch wrapper to run the
chain.

## `#[async_exec]` on beans (W10 phase 4)

Beans submit heavy method bodies to the `PoolExecutor` with the same
`#[async_exec]` attribute as controllers — the method is rewritten into a
synchronous wrapper returning `Result<JobHandle<T>, RejectedError>`:

```rust
#[derive(Clone)]
pub struct ReportService {
    executor: PoolExecutor,   // default field name; override with executor = "name"
}

#[bean]
impl ReportService {
    pub fn new(executor: PoolExecutor) -> Self {
        Self { executor }
    }

    #[async_exec]
    async fn generate_pdf(&self, id: u64) -> Vec<u8> { /* heavy work */ }
}
```

Pure per-method codegen (shared emitter with `#[routes]` in
`codegen/transverse.rs`): no registration hook, so it needs nothing at
`build_state()` and composes with `#[bean(lazy)]`. Constraints: `async fn`
taking `&self`; cannot be combined with `#[scheduled]`, `#[consumer]`,
`#[post_construct]`, or a method-level `#[intercept]` on the same method
(compile errors). The full matrix (plus the controller-only route/`#[sse]`/
`#[ws]`/`#[fallback]` conflicts) is enforced by one shared validator,
`validate_async_exec_method` in `r2e-macros/src/extract/async_exec.rs`, called
by both the bean and controller hosts.

**Impl-level `#[intercept(...)]` does not wrap `#[async_exec]` methods.** An
impl-level interceptor covers only the `#[scheduled]`/`#[consumer]` methods in
the block (which have a dispatch wrapper); an `#[async_exec]` method in the same
impl is left un-intercepted, because its pool-submission wrapper runs no
interceptor chain. This is deliberately allowed (a mixed impl with consumers
plus an async_exec helper compiles); only a *method-level* `#[intercept]` on an
`#[async_exec]` method is a hard error. See `docs/claude/executor.md` for the
full `PoolExecutor` story.

## `#[post_construct]`

Lifecycle hooks called **after the entire bean graph is resolved**. All dependencies are available when hooks fire.

Since W10 phase 3 the same attribute also works on **controller** `#[routes]`
impls (the controller core reuses the bean-level transverse machinery). The
signature rules are identical; only the timing differs:

- **Bean hooks** run inside `build_state()` — after every factory bean is
  constructed, before subscribers/scheduled sources are drained.
- **Controller-core hooks** run **later**, at startup during
  `register_controller` / `build_with_consumers` (cores are built *after* the
  bean graph, at registration), **before** that app's consumer registrations
  begin. An `Err` aborts startup (`serve` returns `Err`; `build_with_consumers`
  panics — same shape as a bean `#[post_construct]` failure panicking
  `build_state()`).

On controllers, `#[post_construct]` on a route / `#[scheduled]` / `#[consumer]`
method, with extra params, or carrying `#[intercept]`, is a compile error (a
plain lifecycle hook has no dispatch wrapper). See
`examples/example-app/tests/transverse/controller_transverse.rs`.

### Constraints

- Method signature: `fn name(&self)` or `async fn name(&self)` — no extra parameters.
- Return type: `()` or `Result<(), Box<dyn Error + Send + Sync>>`.
- Multiple `#[post_construct]` methods on a single bean are called in **declaration order**.
- Execution order across beans: **topological order** (same as construction order).
- If a hook returns `Err`, `try_build_state()` yields `BeanError::PostConstruct(String)` (and `build_state()` panics with that message).

### Example

```rust
#[derive(Clone)]
pub struct CacheService {
    pool: SqlitePool,
}

#[bean]
impl CacheService {
    pub async fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    #[post_construct]
    async fn warm_cache(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // load frequently accessed data into memory
        Ok(())
    }

    #[post_construct]
    fn log_ready(&self) {
        tracing::info!("CacheService ready");
    }
}
```

### Generated code

The `#[bean]` macro generates:
1. `impl PostConstruct for CacheService` — wraps all `#[post_construct]` methods into a single async future, calling them in declaration order.
2. `fn after_register(registry)` on the `Bean`/`AsyncBean` impl — calls `registry.register_post_construct::<Self>()`.

### When to use

| Use `#[post_construct]` for | Don't use for |
|---|---|
| Cache warming | Construction logic (use the constructor) |
| Stale data cleanup | Registering event listeners (use `#[consumer]`) |
| Database migrations | Periodic tasks (use `#[scheduled]`) |
| Validation that needs other beans | Simple field init |

## `#[on_start]` — startup observers

The phase **after** `#[post_construct]`: hooks that run at boot once the whole
bean graph **and** every controller core exist, before anything is served. Works
on `#[bean]` impls **and** `#[routes]` controller impls, with the same signature
rules (`&self` only, sync or async, `()` or `Result<(), Box<dyn Error + Send +
Sync>>`) and the same rejection matrix as `#[post_construct]` / `#[pre_destroy]`
(a route / `#[scheduled]` / `#[consumer]` / `#[async_exec]` / another lifecycle
marker / `#[intercept]` on the same method, or extra params, is a compile error).

```rust
#[bean]
impl SearchIndex {
    pub fn new(repo: DocRepo) -> Self { /* ... */ }

    #[on_start(order = -10)]           // ascending; default 0
    async fn warm(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.repo.prime_index().await?;
        Ok(())
    }
}
```

Semantics:

- **When:** after all `#[post_construct]` hooks and consumer registrations,
  **before** the plugins' serve hooks, before the builder's `.on_start(...)`
  closures, and before the TCP bind.
- **Order:** `order = N` is an `i32`, default `0`; all hooks (beans +
  controllers) are collected into one list, sorted **ascending** with a stable
  sort — ties keep registration order, and bean hooks precede controller hooks at
  equal `order` because the graph is built first. Several `#[on_start]` methods
  per impl are allowed and keep declaration order.
- **Err:** **aborts boot** — remaining hooks are skipped, started work is rolled
  back (`abort_started_work`) and the error is propagated exactly like a builder
  `.on_start` error.
- **Override skip:** the hook reads its bean by value from the resolved graph, so
  a pinned `override_bean` is the instance it runs against; pinning the observing
  bean itself skips its registration, so the hook does not run at all (same rule
  as `#[post_construct]` / `#[scheduled]`).
- **Wiring:** `#[bean]` generates `impl OnStart for T`
  (`fn on_start_hooks(&self) -> Vec<(i32, OnStartHook)>`) + an `after_register`
  calling `BeanRegistry::register_on_start::<Self>()`; the builder drains them at
  `build_state()` (`take_on_start_hooks` → `collect_bean_on_start`). A controller
  core is not `Clone`, so it cannot impl `OnStart`; the generated
  `Controller::on_start(core)` returns the same `(i32, OnStartHook)` pairs from
  the core `Arc`, queued at `register_controller`.
- **`once`:** `#[on_start(once)]` runs the hook **once per process** instead of
  once per startup — the attribute form of `AppBuilder::on_start_once`. It
  changes nothing in production (one boot = one cycle); under `r2e dev` the
  binary is hot-patched in place, and a `once` hook runs on the first cycle
  only, so crash recovery / lock claiming / one-off backfills stop repeating on
  every patch. A patch that *changes* the hook body does not re-run it (the
  guard is a process-global flag, not a fingerprint). Composes with `order`
  (`#[on_start(once, order = -10)]`) — the guard sits inside the hook body, so
  the position in the global ordering is the same either way. Full contract:
  `docs/claude/dev-reload-config-semantics.md` § Q8.
- **`#[bean(lazy)]`:** rejected (a lazy bean has no instance at registration
  time to observe from) — same rule as `#[post_construct]` / `#[pre_destroy]`.
- **Test boot:** unlike `#[pre_destroy]`, `#[on_start]` **does** run under
  `build_with_consumers` / `TestApp::boot` — booting a test app is a real
  startup. (There is no shutdown in a test boot, hence the asymmetry.) A failing
  hook panics there, since `build_with_consumers` is infallible.

## `#[pre_destroy]` — disposal hooks

The `@PreDestroy` counterpart of `#[post_construct]`, on `#[bean]` impls **and**
`#[routes]` controller impls. Identical signature rules (`&self` only, sync or
async, `()` or `Result<(), Box<dyn Error + Send + Sync>>`) and the same rejection
matrix (a route / `#[scheduled]` / `#[consumer]` / `#[async_exec]` /
`#[post_construct]` / `#[intercept]` marker on the same method, or extra params,
is a compile error).

```rust
#[bean]
impl ConnectionPool {
    pub fn new(cfg: PoolConfig) -> Self { /* ... */ }

    #[pre_destroy]
    async fn close(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.drain_and_close().await?;
        Ok(())
    }
}
```

Semantics:

- **When:** during graceful shutdown, in the async shutdown phase (mirrors where
  `#[post_construct]` sits at startup, reversed). Controller hooks run first,
  then bean hooks; within each group, **reverse registration order** (last
  registered disposes first), so a controller/bean disposes before the beans it
  injected.
- **Err:** logged (`eprintln!("[r2e] #[pre_destroy] …")`) and **swallowed** —
  disposal never aborts shutdown; later disposers still run.
- **Override skip:** pinning the bean (`override_bean`) skips its registration,
  so `register_pre_destroy` is never queued and the hook does not run — same rule
  as a skipped `#[scheduled]`/`#[post_construct]`.
- **Wiring:** `#[bean]` generates `impl PreDestroy for T` + an `after_register`
  calling `BeanRegistry::register_pre_destroy::<Self>()` (the bean is read by
  value from the resolved graph at `build_state()`, disposers reversed). A
  controller core is not `Clone`, so it cannot impl `PreDestroy`; the generated
  `Controller::pre_destroy(core)` runs the hooks directly from the core `Arc`,
  queued at `register_controller` and awaited at shutdown.
- **Test boot without serve:** `build_with_consumers` / `TestApp::boot` never
  enter the shutdown phase, so `#[pre_destroy]` hooks do not fire there — drive
  them with a serve + `StopHandle::stop()` test (see
  `examples/example-app/tests/transverse/pre_destroy.rs`).

## Lifecycle for `.provide()`-d / plugin beans

`#[post_construct]` above attaches to **factory** beans (`#[bean]`/`register`).
Values entering the graph via `.provide(instance)` — including every plugin's
`Provided` beans — are lifecycle citizens too, but **opt-in explicitly** (there
is no trait detection on stable):

| | Post-construct | Pre-destroy (disposal) |
|---|---|---|
| Hook trait | `PostConstruct` | `PreDestroy` (`fn pre_destroy(&self) -> Pin<Box<dyn Future<Output=()> + Send>>`) |
| Factory bean (`#[bean]`) / controller | `#[post_construct]` method | `#[pre_destroy]` method (see above) |
| Plain `.provide()` | `AppBuilder::provide_with_post_construct(value)` | `AppBuilder::provide_with_pre_destroy(value)` |
| Plugin `Provided` bean | n/a — `build` is async + fallible, initialize inline | `ctx.run_pre_destroy::<T>()` in `setup` |
| Registry primitive | `BeanRegistry::register_provided_post_construct::<T>()` | `BeanRegistry::register_pre_destroy::<T>()` |

The `#[pre_destroy]` attribute (factory beans + controllers) generates the
`PreDestroy` impl / controller override and the `register_pre_destroy` hook for
you — the rows below are the imperative form for `.provide()`-d / plugin values.

**Both surfaces exist because neither alone covers both audiences**: a plain
`.provide()` user can't reach a plugin's framework-deposited `Provided` element,
and a plugin-only method wouldn't help direct `.provide()` users. Both funnel
into the same `BeanRegistry` primitives.

Semantics (all tested in the `r2e-core/tests/di/` + `tests/plugin/` targets):

- **Hooks read the target bean by type from the resolved graph** — so a pinned
  test override (`override_bean` / `pin_provide`) is the value the hook runs
  against, not the pre-override instance.
- **Post-construct ordering:** provided post-constructs run during
  `build_state()`, **after every factory-bean post-construct**, in registration
  order. Failures surface as the same `BeanError::PostConstruct` (→
  `build_state()` panics).
- **Disposal (`PreDestroy`) ordering:** disposers materialize against the
  resolved graph, ride on the `BeanContext`, are drained at `build_state()` and
  folded into the **async shutdown phase** — running after the plugin async
  shutdown hooks, in **reverse registration order** among themselves (last
  registered disposes first). This is the `@PreDestroy` foundation; existing
  subsystems (Scheduler/Executor) still cancel via plugin shutdown hooks.

## Construction order

**Guaranteed:** a bean is constructed after every bean it declares as a
dependency (constructor parameter, `#[inject]` field, `#[producer(after(..))]`),
whatever the registration order. `#[post_construct]` hooks run in that same
order, after the whole graph is built.

**Not guaranteed:** the relative order of two beans with no dependency path
between them. It is whatever `BeanRegistry::topological_sort`
(`r2e-core/src/beans/graph.rs`) yields. Today that is Kahn's algorithm over a
`Vec` used as a stack: the ready beans are seeded in registration order and
popped from the end, so unrelated beans are built in **reverse registration
order** (last registered, first built), and a bean whose last dependency was
just built is built immediately, ahead of earlier-registered unrelated beans.
Registering `[A, B, C→B]` builds `B, C, A`. This is an implementation detail:
it is not tested as a contract, and module/plugin registration positions feed
into it. Do not rely on it.

The case that bites: a registry-style bean (`Vec`-backed, filled by other
beans' constructors) read **inside a constructor** sees 0 or N entries
depending on that order. Make the order explicit instead:

- have the reader depend on the contributors (`#[producer(after(A, B))]` for a
  dependency the body never reads), or
- read the registry later — in `#[post_construct]` (every bean is built) or
  `#[on_start]` — rather than in the constructor.

## Key files

- `r2e-core/src/beans/` — `traits.rs` (`Bean`, `AsyncBean`, `Producer`, `PostConstruct`, `Registrable`), `context.rs` (`BeanContext`), `registry.rs` + `registry_provide.rs` (`BeanRegistry`), `graph.rs`/`resolve.rs` (graph + resolution), `reuse.rs` (dev-reload fingerprints), `error.rs` (`BeanError`)
- `r2e-core/src/type_list.rs` — HList state (`HCons`/`HNil`), `HasBean`, `BeanAccess` (`state.get::<T>()`), `BeanLookup` (`state.bean::<T>()`), `BuildHList`, `AllSatisfied`, `ControllerTuple`
- `r2e-core/src/builder/` — unified `register()`, `provide()`, `when()` + `config_flag()` / `profile_is()`, `with_default_bean()`/`register_override()` (last-wins override), async `build_state()` / `try_build_state()`; `RegisterController` / `RegisterControllers` extension traits (typed phase, `builder/typed.rs`)
- `r2e-macros/src/attrs/bean_attr.rs` — `#[bean]` (sync + async detection, `#[config]` param support, `Option<T>` detection, `#[consumer]`/`#[scheduled]`/`#[intercept]`/`#[post_construct]`/`#[pre_destroy]`/`#[on_start]`/`#[async_exec]` scanning), delegating the actual `EventSubscriber` / `ScheduledSource` / `PostConstruct` / decorator-fill / dispatch-wrapper / pool-submission codegen to the shared `codegen/transverse.rs`
- `r2e-macros/src/codegen/transverse.rs` — shared "transverse" (off-request) codegen reused by **both** `#[bean]` and `#[routes]` controller cores: `scan_post_construct_methods` + `post_construct_impl`, `scan_on_start_methods` + `on_start_impl`/`on_start_pushes`, `scheduled_source_impl`/`scheduled_task_defs`, `event_subscriber_impl`/`event_subscribe_blocks`, `deco_container_and_fill`, `intercepted_dispatch_wrapper`, `async_exec_method` (parameterized over impl-target type and decorator-slot access)
- `r2e-macros/src/derives/bean_derive.rs` — `#[derive(Bean)]` (`#[inject]` + `#[config]` field support, `Option<T>` detection)
- `r2e-macros/src/attrs/producer_attr.rs` — `#[producer]` macro (`Option<T>` detection)
- `r2e-macros/src/util/type_utils.rs` — `unwrap_option_type()` helper shared by all bean macros
- `r2e-core/src/di/event_subscriber.rs` — `EventSubscriber` trait (for beans with `#[consumer]` methods)
- `r2e-core/src/di/scheduled_source.rs` — `ScheduledSource` trait (for beans with `#[scheduled]` methods; auto-collected at `build_state()` via `BeanRegistry::register_scheduled_source`)
