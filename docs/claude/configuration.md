# Configuration

## Overview

R2E configuration flows through three layers:

1. **R2eConfig** — flat key-value store, loaded from YAML + env
2. **ConfigProperties** — typed structs derived from R2eConfig
3. **Injection** — `#[config("key")]` for scalars, `#[inject]` for typed config sections (via `load_config`)

---

## R2eConfig

Central configuration store. Flat dot-separated keys → `ConfigValue`.

### Loading

```rust
R2eConfig::load()                          // application.yaml + .env + env vars
R2eConfig::load_with_resolver(&resolver)   // custom SecretResolver
R2eConfig::load_from("patina.yaml")        // custom base file (see below)
R2eConfig::load_profiled_from(file, p)     // custom base file + explicit profile
R2eConfig::from_yaml_str(yaml)             // testing
R2eConfig::empty()                         // testing
```

### Custom base file

`load_from` / `load_profiled_from` / `load_from_with_resolver` replace the
default `application.yaml` with any path. The profile overlay file derives
from the base name — `patina.yaml` + profile `test` → `patina-test.yaml`
(sibling of the base file). Secrets and the `R2E_` env overlay apply
identically.

Unlike `load()` (where a missing `application.yaml` is tolerated — apps may
run on env vars alone), an explicitly requested base file that does not exist
is a `ConfigError::Load`.

On the builder: `.with_config_file("patina.yaml")` before `.load_config::<C>()`.

### Resolution order (lowest → highest priority)

1. `application.yaml` (hierarchies flattened: `app.database.url`)
2. `.env` file (via dotenvy, won't overwrite existing env vars)
3. `${...}` secret placeholders resolved in string values
4. External `ConfigProvider`s registered with `.with_config_provider(...)`
5. `${...}` secret placeholders resolved again for provider-supplied strings
6. Environment variables **prefixed with `R2E_`** (`R2E_SERVER_PORT=8080` ↔ `server.port = "8080"`). The `R2E_` prefix is stripped, the remainder is lowercased, and `_` becomes `.`. The mapping is **strict** — no fuzzy/relaxed matching against existing keys (deliberate: a silently mis-mapped setting is worse than an unaddressable one). Consequence: a key containing `-` or an in-segment `_` (`security.jwt.jwks-url`, `database.max_idle`) is **not addressable** via any `R2E_` var; for env-driven values of such keys, use a `${VAR}` placeholder in YAML (`jwks-url: "${JWKS_URL:}"` — set `JWKS_URL`, unprefixed). Unprefixed process env vars are otherwise ignored so the config namespace does not collide with the general process environment. Use `#[config(env = "VAR")]` on a `ConfigProperties` field if you need to pull in a specific unprefixed variable.

### Methods

| Method | Returns | Description |
|---|---|---|
| `get::<V>("key")` | `Result<V, ConfigError>` | Typed retrieval. `V: FromConfigValue` |
| `try_get::<V>("key")` | `Option<V>` | Returns `None` on missing key or type mismatch |
| `get_or("key", default)` | `V` | With fallback |
| `contains_key("key")` | `bool` | Key existence |
| `has_prefix("prefix")` | `bool` | Any key under the prefix (empty YAML key or empty table `{}` = absent). Section presence primitive. |
| `sub_keys("prefix")` | `Vec<String>` | Distinct immediate child segments, sorted. Map-section primitive. |
| `tree(Some("prefix"))` | `Option<ConfigValue>` | Nested `Map`/`List` subtree rebuilt from the flat keys (`None` = whole config). `None` when nothing lives under the prefix. A YAML subtree comes back as written: empty table = empty `Map`, a map key keeps its dots (`gpt-4.1`), a digit-only map key (`"0"`) stays a key. Backs `SerdeConfig<T>`. |
| `set("key", ConfigValue::...)` | `()` | Insert/overwrite |

---

## ConfigValue & FromConfigValue

```rust
enum ConfigValue {
    String(String), Integer(i64), Float(f64), Bool(bool), Null,
    List(Vec<ConfigValue>), Map(HashMap<String, ConfigValue>),
}
```

YAML hierarchies are flattened to dot-separated keys. Sequences stored as `List` at parent key AND individually (`key.0`, `key.1`).

`FromConfigValue` converts `ConfigValue` to Rust types.
Built-in impls: `String`, `PathBuf`, `i64`, `f64`, `bool`, `i8`–`i32`, `u8`–`u64`, `usize`, `f32`, `Option<T>`, `Vec<T>`, `HashMap<String, V>`.

### Custom types via `#[derive(FromConfigValue)]`

For enums and other types that implement `serde::Deserialize`, derive `FromConfigValue` to bridge serde deserialization:

```rust
#[derive(serde::Deserialize, FromConfigValue, Clone, Debug)]
#[serde(rename_all = "lowercase")]
pub enum AppMode {
    Development,
    Production,
    Staging,
}
```

The derive delegates to `deserialize_value()`, which deserializes `T` straight from the `ConfigValue` through R2E's own serde `Deserializer` (no `serde_json` round-trip). It **coerces strings on typed hints** with the same rules as `FromConfigValue` (`"8080"` → `u16`, `"yes"`/`"1"` → `bool`), so env overrides and resolved `${VAR}` placeholders — always stored as strings — bind to non-string fields. Works with any `Deserialize` type (enums, structs, etc.). Use standard serde attributes (`#[serde(rename_all)]`, etc.) for customization. Errors keep the caller's `key`.

The `deserialize_value<T: DeserializeOwned>(value, key)` helper is also available for manual `FromConfigValue` impls.

---

## Secrets & External Secret Providers

### Syntax in YAML string values

| Pattern | Source | Redacted (`ConfigValue::Secret`) |
|---|---|---|
| `${VAR}` / `${VAR:default}` | Env var (bootstrap Phase 1) | no (use `SecretString` field type to redact) |
| `${env:VAR}` / `${env:VAR:default}` | Explicit env var (bootstrap Phase 1) | no |
| `${file:/path}` | File contents (trimmed, bootstrap Phase 1, no default) | **yes** |
| `${<prefix>:<ref>}` / `${<prefix>:<ref>:default}` | External `SecretProvider` / `SecretSource` (Phase 2 async) | **yes** |

Rules (`secrets::resolve_placeholders` & `templates`):

- **Two-phase boot resolution**:
  1. Phase 1 (`load_config`, sync) reads raw YAML + `.env` + profile overlay and builds a bootstrap preview (`r2e_config()`, `config_flag()`, `active_profile()`).
  2. Phase 2 (`try_build_state().await`, async) resolves bootstrap placeholders (`env:`, `file:`, plain `${VAR}`) on a bootstrap view, runs async `ConfigProvider::load`, skips any unreferenced `SecretProvider` with no YAML section (so test overrides don't require vault credentials), initializes needed `SecretProvider`s with `SecretProviderContext { profile, bootstrap_config }`, single-pass compiles raw YAML templates (preventing double-interpolation from env vars and preserving `${file:...}` taint), batch-resolves all `${<prefix>:...}` references via `SecretSource::resolve_batch`, renders `ConfigValue::Secret(SecretString)`, and binds `LoadableConfig`.
- **Registration & testing overrides on `AppBuilder`** (order-independent with `load_config`):
  - `.with_secret_provider(provider)` (`SecretProvider` configured from bootstrap YAML, e.g. `InfisicalSecretProvider::new()`, `HttpJsonSecretProvider::new("vault")`),
  - `.with_secret_source(prefix, source)` (already-connected `SecretSource`),
  - `.with_secret_resolver(prefix, resolver)` (bridges a sync `SecretResolver`),
  - `.override_secret_source(prefix, source)` / `.override_secret_provider(provider)` (first-wins pinned test/dev override matching `override_bean`, e.g. with `InMemorySecretSource` or `DisabledSecretSource`),
  - `.with_secret_refresh_cooldown(duration)` (optional minimum cooldown between on-demand refreshes).
- **External secret values are opaque & anti-double-interpolation**: values returned by a `SecretSource` or `${file:...}` are never re-expanded, and env var expansion (`${VAR}`) can never inject `${<prefix>:...}` references into external secret providers.
- **Confidentiality**: `SecretString` redacts `Debug` (`SecretString([REDACTED])`), implements neither `Display` nor `Serialize`, compares in constant time, and zeroes memory on drop. `ConfigValue` is `#[non_exhaustive]` with `ConfigValue::Secret(SecretString)` so `Debug` (`R2eConfig`, `LiveConfigSnapshot`) and serde `ValueDeserializer` errors (including `char`) never echo secret bytes.
- **Live template hot-reload, dynamic lookup & introspection**: `LiveConfigRegistry` retains the compiled template dependency graph (`SecretRef -> YAML keys`) and connected `SecretSource` handles. `SecretSource::watch` (supervised by `supervise_secret_watch`) pushes rotations via `SecretUpdateSink::set` / atomic `set_many` (re-rendering interpolated strings, lists, maps, and 1-to-N fan-out) and signals outages via `set_error` / `set_all_errors` (`is_stale() == true`, last value preserved) / `mark_healthy()`. Call `live_handle.refresh().await` or `registry.refresh_key/refresh_secret/refresh_prefix` for cancellation-safe single-flight on-demand refresh (`refresh_prefix` uses `SecretSource::refresh_batch`), `registry.secret_source(prefix)` / `resolve_secret(prefix, name)` / `resolve_secret_ref("prefix:name")` for runtime dynamic lookup (e.g. per-tenant secrets not declared in YAML), and `registry.secret_provider_statuses()` / `has_stale_secrets()` for `/health` / readiness probes.
- **The default is everything after the first colon, verbatim** — `${VAR:-1}` is `-1`, `${VAR:http://localhost:8080}` keeps its colons, `${VAR:}` is empty. Unregistered well-known secret schemes (`infisical:`, `vault:`, `aws:`, `gcp:`, `azure:`, `kms:`, `secret:`, `secrets:`) emit a warning if they silently fall through as `:default`. Transport/auth errors from a `SecretSource` fail fast and never fall back to `:default`.
- **One error names every missing variable/secret**: `ConfigError::NotFound("A, infisical:B")`, gathered over the whole config.

Synchronous custom resolvers implement `SecretResolver`: `fn resolve(&self, reference: &str) -> Result<String, ConfigError>`.
Built-in test/dev sources: `InMemorySecretSource` (mutable thread-safe map with redacted `Debug`) and `DisabledSecretSource` (always returns `NotFound` so `:default` works while required refs fail fast).
Reusable external provider building blocks (`SecretFetcher`, `SecretCache`, `PollingSecretEngine`, `HttpAuth`/`TokenManager`, `load_ca_cert_pem`, `HttpJsonSecretProvider`, `InfisicalSecretProvider` with `enabled: false`, `recursive`, and `ca-cert-path`) live in the `r2e-secrets` crate (`r2e` feature `secrets`).

---

## Config Providers and Live Config

`ConfigProvider` is the Quarkus-like extension point for sources such as Vault.
Register providers before `load_config`:

```rust
AppBuilder::new()
    .with_config_provider(VaultConfigProvider::new(...))
    .load_config::<RootConfig>()
```

Provider `load(&mut R2eConfig, ConfigProviderContext)` runs during
`load_config`, before typed `ConfigProperties` are built. Provider values are
therefore visible to typed config, `#[config("...")]`, and bean dependencies.
The process env overlay is applied again after providers, so `R2E_` values keep
the highest boot-time priority.

Runtime rotation does **not** mutate app-scoped `#[config]` fields or typed
config beans. Those are boot snapshots. Values that change at runtime flow
through the automatically provided `LiveConfigRegistry` bean. This mechanism has
no confidentiality semantics — it is live/dynamic config (feature flags,
timeouts, URLs, credentials alike); it is unrelated to the boot-time `${...}`
secret placeholders above:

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

`#[live_config("key")]` is also a **field** attribute, symmetric with
`#[config("key")]` — on `#[derive(Bean)]` / `#[derive(DecoratorBean)]` /
`#[derive(BackgroundService)]` structs, on `#[bean]` constructor params, and on
`#[controller]` structs:

```rust
#[derive(Clone, Bean)]
pub struct PricingService {
    #[live_config("pricing.multiplier")] multiplier: LiveConfig<f64>,
}

#[controller(path = "/pricing")]
pub struct PricingController {
    #[live_config("pricing.multiplier")] multiplier: LiveConfig<f64>,
}
```

Like `#[config]`, the field is app-scoped: the handle is resolved once (bean
`build()` / controller `register_controller()`), never per request — what is
live is the *value* the handle reads. `LiveConfigRegistry` is added to the
host's dependency list, so a missing `load_config` is a normal missing-bean
error. Combining `#[live_config]` with `#[config]`, `#[config_section]`,
`#[inject]`, or a request-scoped `#[inject(identity)]` / `#[inject(request)]`
field is a compile error.

- `LiveConfig<T>::get()` reads the current typed value. It is a **cached** read,
  cheap enough for a per-request call: the watch slot is resolved once, at
  handle creation, and the typed conversion runs only when the slot's version
  moved — a steady-state `get()` is an atomic load plus a `T` clone. The cache
  is shared by every clone of the handle. A conversion failure is never cached:
  `get()` keeps returning `Err` (and retrying) until a convertible value is
  published.
- `LiveConfig<T>::subscribe()` returns a `LiveConfigReceiver<T>` for future
  updates; `snapshot()` returns a versioned `LiveConfigSnapshot`.
- Registry slots are **lazy**. `load_config` does not create a watch channel per
  config entry; a slot is materialized on first access (handle creation, a
  registry read, or a provider write) and seeded from the boot config if the key
  was present — at version 1, stamped with the boot timestamp. A key absent at
  boot starts at version 0 with no value, so `get()` reports `NotFound` until
  something writes it.
- `ConfigUpdateSink::set(key, value)` is what provider watchers call when a
  value changes; `ConfigUpdateSink::registry()` hands back the underlying
  `LiveConfigRegistry`.
- A `#[live_config("key")]` key is never presence-validated at startup (the
  value may legitimately be absent at boot, and `get()` returns a `Result`)
  **and never fingerprinted for dev-reload** (see below). It appears in the
  host's config-key list (`Bean`/`Producer::config_keys()`, or
  `<C as ContextConstruct>::config_keys()` for a controller core) with
  `ConfigKeyKind::Live`.
- Values set by `override_config_value` or `R2E_...` env vars are pinned:
  runtime provider updates for those keys are ignored, preserving explicit
  test/process overrides.
- **Typo guard.** Because a live key is never presence-validated, a misspelt
  `#[live_config("db.ulr")]` would otherwise fail silently forever. Creating a
  handle for a key that has no value *and* whose app registered no
  `ConfigProvider` logs a `WARN` naming the key and both likely causes (typo, or
  a value that was expected from a provider). It stays a warning: filling a key
  in later with `LiveConfigRegistry::set` is a legitimate pattern. The
  precondition is `LiveConfigRegistry::is_dead_key(key)`.

### Copied vs subscribed — the two freshness modes

A config value reaches application code in exactly one of two modes, and that
choice — not the type, not whether the key is required — decides how it stays
fresh:

- **Copied** (`#[config]`, `#[config_section]`, `ConfigProperties`,
  `config.get::<T>(…)`): read once at construction and stored by value.
  Freshness comes from **rebuilding** the holder, so these keys **are**
  fingerprinted — under `r2e dev`, editing one rebuilds the declaring bean and
  its dependents.
- **Subscribed** (`#[live_config]` → `LiveConfig<T>`): the handle binds a
  registry slot and reads through it. Freshness comes from **pushing** a new
  value into the slot (`ConfigUpdateSink`, `override_config_value`, or the
  per-cycle re-seed under dev-reload), so these keys are deliberately **not**
  fingerprinted — a rebuild would hand back an identical handle.

`config_keys()` entries are `(key, type_name, ConfigKeyKind)`:

| Kind | Declared by | Key is | Presence-validated | Fingerprinted |
|---|---|---|---|---|
| `Required` | `#[config("k")] x: T` | exact key | yes | yes |
| `Optional` | `#[config("k")] x: Option<T>` | exact key | no | yes |
| `Section` | `#[config_section(prefix = "p")]` | **prefix** | no¹ | yes (whole subtree) |
| `Live` | `#[live_config("k")]` | exact key | no | **no** |

`kind.is_required()` drives startup presence validation;
`kind.is_fingerprinted()` (false only for `Live`) drives dev-reload rebuild
invalidation; `kind.is_prefix()` (true only for `Section`) tells the fingerprint
to hash `R2eConfig::prefix_fingerprint(prefix)` — every key under the prefix —
instead of one exact value. `Optional` is a *copied* kind: not required, but
still fingerprinted.

¹ A section validates itself at construction: `ConfigProperties::from_config`
reports a missing or mistyped field and the generated init panics naming the
prefix. The section's field set lives in the typed struct, not in the attribute,
so a key-level presence check here could not even enumerate what to check.

Under `r2e dev` the `LiveConfigRegistry` has one stable identity for the whole
session and is re-seeded from the fresh config on every hot patch, so the two
modes behave as advertised across a hot patch: editing a **live** key in YAML is
*pushed* into the existing handles without rebuilding anything, while editing a
**copied** key (plain `#[config]`, or any key under a `#[config_section]`
prefix) *rebuilds* the declaring bean and its dependents. Full details in
[dev-reload-config-semantics.md](./dev-reload-config-semantics.md).

Provider watchers start with the server lifecycle and receive a
`ConfigWatchContext` with the active profile and shutdown token. A provider
that cannot watch can implement only `load`.

---

## ConfigProperties — typed config structs

`#[derive(ConfigProperties)]` generates a struct that reads its fields from `R2eConfig` using a runtime prefix.

**There is no struct-level prefix attribute.** The prefix is always provided at the injection site or call site.

### Struct attributes

| Attribute | Effect |
|---|---|
| `#[config(derive_default)]` | Also emit `impl Default` from the declared defaults (opt-in). See below. |
| `#[config(prefix = "...")]` | Accepted and **ignored** (legacy); the prefix comes from the call site. |

#### `#[config(derive_default)]`

Apps were restating every `#[config(default = ...)]` in a hand-written `Default`
impl, where the two copies drift apart silently. The opt-in flag emits the impl
from the declared defaults instead.

The contract is the strong one:

```
Settings::default() == Settings::from_config(&R2eConfig::empty(), None).unwrap()
```

so the derive can only use, per field, the value config loading would produce
for an absent key:

| Field shape | `Default` init |
|---|---|
| `#[config(default = expr)]` | `expr` (the same tokens `from_config` uses) |
| `Option<T>` | `None` |
| `#[config(skip)]` | `Default::default()` (as `from_config` does) |
| `#[config(section, default)]` / map section | `Default::default()` / empty map (as `from_config` does) |
| **required** (none of the above) | **compile error** |

A required field has no absent-value — `from_config` fails on it — so no
`Default` could agree; the derive refuses instead of inventing
`Default::default()` and letting the two silently diverge. The remedy in the
message: add a `#[config(default = ...)]`, make it `Option<T>`, or drop
`derive_default` and write the impl by hand.

**Opt-in, not automatic**, so a struct with a hand-written `Default` (in-tree or
downstream) keeps it and there is no conflicting-impl breakage. Compile-fail
case: `r2e-compile-tests/cases/config/fail/config_derive_default_required_field.rs`.

### Field resolution

Each field resolves to: **`prefix + "." + field_name`** (or `field_name` alone if prefix is `None`).

### Field attributes

| Attribute | Effect | Example |
|---|---|---|
| *(none)* | Required. Error if missing. | `pub url: String` |
| `Option<T>` | Optional. `None` if missing. | `pub timeout: Option<i64>` |
| `#[config(default = value)]` | Fallback if missing | `#[config(default = 10)] pub pool_size: i64` |
| `#[config(default = "str")]` | String default (auto `.into()`) | `#[config(default = "hello")] pub greeting: String` |
| `#[config(key = "custom.path")]` | Override key (relative to prefix) | `#[config(key = "jwks.url")] pub jwks_url: String` |
| `#[config(env = "VAR")]` | Env var fallback if key missing | `#[config(env = "DATABASE_URL")] pub url: String` |
| `#[config(section)]` | Nested sub-struct (recursive `from_config()`) | `#[config(section)] pub database: DatabaseConfig` |
| `#[config(section, default)]` | Section falling back to `Default::default()` when its prefix is absent (requires `T: Default`) | `#[config(section, default)] pub server: ServerConfig` |
| `#[config(section)]` on `HashMap`/`BTreeMap<String, T>` | Map-valued section: one `T: ConfigProperties` entry per sub-key; absent prefix → empty map | `#[config(section)] pub upstreams: HashMap<String, UpstreamConfig>` |
| `#[config(skip)]` | Never read from config; initialized with `Default::default()`. Not combinable with other config attrs. | `#[config(skip)] resolved_token: Option<String>` |
| `/// doc comment` | Description in validation errors | `/// Connection timeout` |

Attributes combine: `#[config(key = "client.id", default = "my-app")]`.

### Two sections of the same type are a compile error

The generated `register_children` provides each `#[config(section)]` as a bean
**by type**. Two fields of the same section type both call
`registry.provide::<T>()`, so the last one silently wins and every
`#[inject] T` reads whichever that was:

```rust
#[config(section)] pub database: DatabaseSettings,
#[config(section)] pub run_database: DatabaseSettings,   // compile error
```

R2E has no bean qualifiers (decisions log: newtypes are the sanctioned answer
for same-typed beans), so the declaration itself is rejected, and the
diagnostic suggests a name for the second type. `Option<T>` sections are
unwrapped before the comparison; map-valued sections are exempt (they provide
the map, not `T`). Compile-fail case:
`r2e-compile-tests/cases/config/fail/config_duplicate_section_type.rs`.

Priority for a field: **YAML > env var (`#[config(env)]`) > default > error/None**.

### Optional sections are presence-based

`#[config(section)] pub tls: Option<TlsConfig>` resolves to `None` iff **no
key lives under the section prefix** (checked with `R2eConfig::has_prefix`;
an empty YAML key `tls:` counts as absent). If the prefix is present, the
section is parsed and any error surfaces — a present-but-invalid section is
an error, not a silent `None`. This makes `Option<Section>` reliable even
when every field of the section has a default.

### garde validation

When the struct also derives `garde::Validate`, the derive appends a
`validate_with(&Context::default())` call after construction and maps the report
to `ConfigError::Validation`, one `ConfigValidationDetail` per violation, keyed
`<prefix>.<garde path>`. The trigger is purely syntactic: a `#[garde(..)]`
attribute on any field (including `#[config(skip)]` ones) or on the struct.
That is safe because `garde` is only a known attribute when `Validate` is
derived. Nested sections are validated by their own `from_config`, so they
don't need `#[garde(dive)]` to be checked (they still need `#[garde(dive)]` or
`#[garde(skip)]` to satisfy garde's derive).

### Why `#[config(section)]` is required

The derive macro operates on tokens only — it cannot resolve traits. It cannot tell whether a field implements `FromConfigValue` (scalar) or `ConfigProperties` (nested struct). `#[config(section)]` tells the macro to generate `T::from_config(...)` instead of `config.get::<T>(...)`.

### Example: nested sections

```rust
#[derive(ConfigProperties, Clone, Debug)]
pub struct DatabaseConfig {
    pub url: String,
    #[config(default = 5)]
    pub pool_size: i64,
}

#[derive(ConfigProperties, Clone, Debug)]
pub struct AppConfig {
    pub name: String,
    #[config(section)]
    pub database: DatabaseConfig,         // required section
    #[config(section)]
    pub tls: Option<TlsConfig>,           // optional section — None if absent
}
```

```yaml
app:
  name: "my-app"
  database:
    url: "postgres://localhost/mydb"
    pool_size: 20
  # tls omitted → None
```

With `prefix = "app"`: `app.name` → scalar, `app.database` → delegates to `DatabaseConfig::from_config(&config, Some("app.database"))`.

### Map-valued sections

`#[config(section)]` on a `HashMap<String, T>` or `BTreeMap<String, T>` (key
must be `String`, `T: ConfigProperties`) enumerates the immediate sub-keys of
the section prefix (`R2eConfig::sub_keys`) and parses each as its own
section. An absent prefix yields an empty map. Entries are **not** registered
as beans (all entries share one type).

```rust
#[derive(ConfigProperties, Clone, Debug)]
pub struct RegistryConfig {
    #[config(section)]
    pub upstreams: HashMap<String, UpstreamConfig>,   // one entry per sub-key
}
```

```yaml
upstreams:
  npm:
    url: "https://registry.npmjs.org"
  docker:
    url: "https://registry-1.docker.io"
    enabled: false
```

### Tagged enum sections

`#[derive(ConfigProperties)]` works on enums with `#[config(tag = "...")]` —
the tag key (relative to the prefix) selects the variant; the selected
variant's payload is parsed as a section at the **same** prefix
(internally-tagged, like patina's storage backend switch):

```rust
#[derive(ConfigProperties, Clone, Debug)]
#[config(tag = "backend")]                 // reads "<prefix>.backend"
pub enum StorageConfig {
    S3(S3Config),                           // matches backend: s3
    #[config(default)]                      // used when the tag key is absent
    Filesystem(FilesystemConfig),
}
```

```yaml
storage:
  backend: s3        # selects S3; S3Config parses from "storage.*"
  bucket: my-bucket
```

- Variants are **unit** or **single-field tuple** (field: `ConfigProperties`).
- Tag matching: snake_case of the variant name by default;
  `#[config(rename_all = "lowercase" | "snake_case" | "kebab-case")]` on the
  enum, `#[config(rename = "...")]` per variant.
- `#[config(default)]` on one variant: constructed when the tag key is
  absent. Without it, a missing tag is `ConfigError::NotFound`.
- An unknown tag value is `ConfigError::Deserialize` listing the expected values.
- `Children = TNil` (variant payloads are not auto-registered as beans);
  metadata is the tag key only — payload validation happens via `from_config`.

For **data-shaped** enums (a scalar value like `mode: strict`), keep using
`#[derive(FromConfigValue)]` via serde instead.

### Manual usage (outside injection)

```rust
let config = R2eConfig::load()?;
let db = DatabaseConfig::from_config(&config, Some("app.database"))?;
```

### Generated trait

```rust
trait ConfigProperties {
    type Children;  // type-level list of nested section types; NoChildren for leaves
    fn from_config(config: &R2eConfig, prefix: Option<&str>) -> Result<Self, ConfigError>;
    fn properties_metadata(prefix: Option<&str>) -> Vec<PropertyMeta> { vec![] }  // default no-op
    fn register_children(&self, registry: &mut BeanRegistry) {}  // default no-op
}
```

### Supported manual implementations

When the derive can't express a shape, a manual impl is **supported public
API** — only `type Children` and `from_config` are required:

```rust
use r2e::prelude::*;   // ConfigProperties, NoChildren, PropertyMeta, R2eConfig, ConfigError

impl ConfigProperties for MyDynamicConfig {
    type Children = NoChildren;

    fn from_config(config: &R2eConfig, prefix: Option<&str>) -> Result<Self, ConfigError> {
        // build from config.sub_keys(...) / config.has_prefix(...) / config.get(...)
    }
}
```

`R2eConfig::has_prefix(prefix)` (any key under the prefix, empty YAML key =
absent) and `R2eConfig::sub_keys(prefix)` (distinct immediate child segments,
sorted) are the supported primitives for dynamic shapes. Do not reach into
`r2e::type_list` or `r2e::config::typed` internals.

`register_children` is generated by the derive macro. For each `#[config(section)]` field, it calls `registry.provide(child.clone())` and recursively `child.register_children(registry)`. For `Option<T>` sections, it only registers when `Some`. This enables `load_config::<Root>()` to automatically register all nested config types as beans.

**Optional sections are not `#[inject]`-able**: an `Option<T>` section is excluded from the compile-time `Children` list (it may be absent), so `#[inject] tls: TlsConfig` won't resolve — inject the parent config and read the `Option` field instead. Map-valued sections are likewise not registered as beans (all entries share one type).

### Serde-only config types — `SerdeConfig<T>`

For settings structs that live in a framework-free crate (or need serde shapes
the derive cannot express: `untagged`, `default = "fn"`, enums inside
`Vec<struct>`, …), wrap any `T: DeserializeOwned + Clone + Send + Sync + 'static`
in `SerdeConfig<T>` — a ready-made `ConfigProperties` impl. No
`#[derive(ConfigProperties)]` needed:

```rust
#[derive(serde::Deserialize, Clone, Debug)]
pub struct AppConfig {
    pub name: String,
    #[serde(default)]
    pub engines: Vec<EngineConfig>,
}

AppBuilder::new()
    .load_config::<SerdeConfig<AppConfig>>()   // root; or nest it as a section
    // provides SerdeConfig<AppConfig> AND AppConfig — `#[inject] cfg: AppConfig` works
```

It works everywhere a `ConfigProperties` type does: `load_config`,
`provide_config`, a plugin's `type Config`, and as a `#[config(section)]` field
of a derived struct (a "serde island": `#[config(section)] pub app:
SerdeConfig<AppConfig>`). `type Children = TCons<T, TNil>`, so the inner `T` is
registered and injectable. `Deref` / `into_inner()` give access to `T`. Being a
`ConfigProperties` type it gets the `config_derived_scope` dev-reload exemption
like any derived section.

**Flat keys are the source of truth.** The section is rebuilt with
`R2eConfig::tree(prefix)` from the flat key map, so the `R2E_*` env overlay and
`override_config_value` — which only ever write flat keys — are visible,
including on indexed keys (`R2E_APP_ENGINES_0_KEY` / `app.engines.0.key`).
`tree` rules: a parent `List` seed is merged element-wise with its indexed
overrides (an index past the seed extends it; gaps become `Null`); dense
`0..n` indices with no seed form a list; sparse or non-canonical indices
(`01`) form a map; children win over a scalar at the same key. An absent or
`null` section deserializes from an empty map (so all-`#[serde(default)]`
structs load without any YAML).

**A YAML subtree is read as written** (#1471): an empty table (`limits: {}`)
is an empty map, not a missing field; a map key keeps its dots (`gpt-4.1` is
one key of a `HashMap<String, _>`); a digit-only map key (`"0"`, `200`) stays
a key. An override by dotted key (`override_config_value`, a provider, `set`)
replaces the YAML key of the same name or lands under the longest YAML map
key it starts with — `plan.models.gpt-4.1.timeout` goes under `gpt-4.1`. The
`R2E_` overlay cannot address a key containing a dot or a dash (strict `_` →
`.` mapping, never relaxed): override such an entry through a `${VAR}`
placeholder in the YAML value instead.

**Coercion.** Strings are coerced on typed hints (integers, floats, `bool`,
`char`), scalars format into `String` fields, a single scalar is a
one-element `Vec`, `Null` reads as `None` / empty map / empty seq. Coercion
does **not** apply below `deserialize_any` — untagged and internally tagged
enums, `#[serde(flatten)]`, `serde_json::Value` fields: serde buffers those
values as stored, so `"8080"` stays a string there.

**Errors.** A serde failure becomes `ConfigError::Deserialize { key, message }`
whose `key` is the r2e key of the offending value
(`cluster.pools.1.backends.0.weight`); a `missing field` error carries the
parent path (`cluster.pools.1.backends.1`) and names the field in `message`.
The path stops at a buffered (internally tagged / untagged) enum: an error
inside one reports the enum's own key (`app.engines.1`). Through
`load_config` it fails the boot in the usual missing-key report.

**Unread keys** (#1477). `SerdeConfig::<T>::unread_keys(config, prefix) ->
Result<Vec<String>, ConfigError>` returns every key under `prefix` that no
field of `T` read, as full r2e keys (`memory.retentoin`,
`memory.stores.1.readonyl`), sorted, a skipped subtree once by its root. It is
a second, discarded deserialization of the same `tree(prefix)` through
`ValueDeserializer::tracking`: the deserializer records the address of every
node handed to `deserialize_ignored_any` in an `IgnoredLog`, and
`IgnoredLog::paths` walks the tree to turn addresses back into paths
(`config/de.rs`). Design notes:

- **Why not expose `ValueDeserializer`** so an app plugs `serde_ignored`: that
  would freeze the deserializer (and its coercion rules) as public API for one
  use case, and push a serde-wrapper recipe onto every app. A strict mode on
  `SerdeConfig` meets the same acceptance criteria with one method and no new
  dependency; `mod de` stays private.
- **Why inside the deserializer, not a `serde_ignored` wrapper**: the tracked
  read is the normal read plus one `push` — the coercions cannot drift.
- **Limits** (tested as such in `tests/config/serde_config.rs`): no false
  positive, but unknown keys next to a `#[serde(flatten)]` field (and inside
  the flattened value) and inside internally tagged / adjacently tagged /
  untagged enum variants are not seen — serde derive buffers them into
  `Content` via `deserialize_any` and never calls `deserialize_ignored_any`
  on our deserializer. `serde_ignored` has the same blind spot.
- **Root reads return the list as is**: with `prefix = None`, `server`,
  `tracing`, `r2e`, `cors`, plugin prefixes… are listed like any other
  undeclared section. Core cannot enumerate the prefixes of plugins (they are
  only known per `Plugin::CONFIG_PREFIX`, at install), so no filter is
  applied; the caller filters, or reads under a prefix.
- Not wired into `load_config`: it is opt-in and the caller decides between a
  warning and a refusal.

**Trade-offs vs. the derive** (deliberate):

- **No aggregated report** — serde stops at the first error, so a boot lists
  one problem at a time instead of every missing key.
- **No `PropertyMeta`** — `properties_metadata` is empty, so introspection
  (`r2e doctor`, docs listing, env-var hints per field) cannot enumerate the
  section's fields.

---

## Injection

### `#[config("key")]` — single value

Reads one scalar from `R2eConfig`. The key is a full dot-separated path. Type must implement `FromConfigValue`.

### `#[inject]` — typed config section (via `load_config`)

When using `load_config::<RootConfig>()`, all `#[config(section)]` children are auto-registered as beans. Inject them directly with `#[inject]`:

```rust
#[controller(path = "/my")]
pub struct MyController {
    #[inject]
    root_config: RootConfig,          // injected from state (auto-registered by load_config)

    #[config("app.name")]
    name: String,                     // single scalar value
}
```

### `#[config_section(prefix = "...")]` — legacy typed section

Reads an entire struct from `R2eConfig` at request time. Type must implement `ConfigProperties`. Still supported for backward compatibility but `#[inject]` with `load_config` is preferred.

### When to use which

| Situation | Use |
|---|---|
| 1–2 isolated values from different sections | `#[config("full.key")]` |
| Typed config section (registered via `load_config`) | `#[inject]` on the config type |
| Config needed outside DI (main, tests) | `ConfigProperties::from_config()` / `AppBuilder::r2e_config()` |
| Plugin behaviour driven by config | `type Config` + `CONFIG_PREFIX` on the plugin (`docs/claude/plugins.md` § Typed Config) — never `r2e_config()` mid-chain |

### In controllers

```rust
#[controller(path = "/my")]
pub struct MyController {
    #[config("app.name")]
    name: String,

    #[inject]
    root_config: RootConfig,       // auto-registered by load_config
}
```

### In beans and producers

```rust
#[bean]
impl SearchService {
    fn new(
        #[config("app.name")] name: String,
        matching: MatchingConfig,           // resolved from BeanContext (auto-registered child)
        other_dep: OtherDep,
    ) -> Self { ... }
}

#[producer]
fn create_search(m: MatchingConfig) -> SearchService { ... }  // MatchingConfig from BeanContext
```

---

## AppBuilder integration

`load_config` is the **sole** config registration point (call before
`.build_state()`); `override_config` (below) only stashes an in-memory config
for `load_config` to consume.

### `load_config::<C>()` — load + provide (the one registration point that reads disk)

The idiomatic way to set up configuration. Loads YAML + env, stores the raw config in the builder, and provides `R2eConfig` in the bean registry. If `C` is not `()`, also constructs the typed config, **auto-registers all nested `#[config(section)]` children as beans** (via `register_children`), and provides both `C` and `R2eConfig` in the compile-time type list.

```rust
AppBuilder::new().load_config::<()>()           // raw + live config registry
AppBuilder::new().load_config::<RootConfig>()   // raw + typed + children + live config registry (preferred)
```

`C` must implement `LoadableConfig` — satisfied by `()` (raw only) and any `T: ConfigProperties`.

`.with_config_file("patina.yaml")` (called before `load_config`) swaps the base
file; the profile overlay becomes `patina-{profile}.yaml`.

When using a root config with nested sections, all children are available for `#[inject]` in controllers and as bean dependencies:

```rust
#[derive(ConfigProperties, Clone, Debug)]
pub struct RootConfig {
    #[config(section)]
    pub app: AppConfig,          // auto-registered as a bean
    #[config(section)]
    pub database: DatabaseConfig, // auto-registered as a bean
}
```

### `provide_config(settings)` — a typed config value already in hand

Same builder phase as `load_config`, for the case where the settings are built
in code rather than read from disk (tests, embedding, `Default::default()`).
`provide(settings)` alone puts only the parent struct in the graph — nested
`#[config(section)]` children stay invisible, so every injector of a child
needs a hand-written producer. `provide_config` runs `register_children` too,
so the parent **and** every recursively nested section land in the graph: the
same bean set `load_config::<C>()` provides, minus the disk read, the
`R2eConfig` bean and the live-config registry.

```rust
AppBuilder::new()
    .provide_config(AppSettings { db: DatabaseSettings { url: ":memory:".into() } })
    .register::<UserController>()   // #[inject] db: DatabaseSettings resolves
    .build_state().await
```

Bound: `C: ConfigProperties + Clone + Send + Sync + 'static`, `C::Children:
TAppend<P>`. The value is pinned like any `provide`d bean — unlike
`load_config`, nothing rebuilds it from `R2eConfig` on a dev-reload cycle.

### `override_config(config)` — stash an in-memory config (test harness)

`AppBuilder::with_config` is **deleted**. `load_config` is the sole config
registration point — even when the config is in memory. `override_config` is a
pure **stash** in the test-harness `override_*` family (`override_bean`,
`override_config_value`) — an in-memory config for tests, not dev-reload
plumbing: it holds a `R2eConfig` that the **next**
`load_config::<C>()` consumes instead of reading disk. `load_config` still does
everything else — profile resolution, the `application-test.yaml` overlay, and
applying any `override_config_value` entries.

```rust
// tests: fully in-memory config
AppBuilder::new()
    .override_config(R2eConfig::from_yaml_str(yaml)?)   // stash
    .load_config::<RootConfig>()                        // consumes the stash, registers sections
```

Semantics and guards:
- `override_config_value` **wins over** `override_config` regardless of call order
  (per-key overrides layer on top of the stashed config).
- `override_config_value` is order-agnostic w.r.t. `load_config` too: called
  *after* it, the key is patched into `R2eConfig` **and** into the
  `LiveConfigRegistry` slot, and pinned there (a provider watch cannot clobber
  it) — exactly what the pre-`load_config` path gets. One gap remains: typed
  `ConfigProperties` sections are constructed *inside* `load_config`, so a late
  override does **not** rebuild them. Override before `load_config` when a typed
  section must see the value.
- Fail-fast: `build_state` panics if `override_config` was set but `load_config`
  was never called; `override_config` combined with `with_config_file` panics.
- Idiomatic guidance: config loaded from disk = just `.load_config::<C>()`;
  reach for `override_config` only for tests with in-memory configs. It is **not**
  dev-reload plumbing — under `dev-reload`, `build()` re-runs per patch and its
  `load_config` re-reads `application.yaml` from disk, so YAML edits apply on the
  next hot-patch.

> `r2e::launch` (production/dev entry point) uses this internally so YAML is read
> once and reused across hot-patches — application code never calls it directly.

---

## Validation

`AppBuilder::register_controller` calls `C::validate_config(config)`:
- Checks all **required** `#[config("key")]` fields exist. An `Option<T>` field is
  optional: a missing key resolves to `None` (no startup failure), an explicit
  `null` also yields `None`, and a type mismatch on a present value still panics.
  Optional keys are exempt from presence validation but still count for
  `dev-reload` fingerprinting (editing one rebuilds the bean).
- Calls `validate_section::<T>(config, Some(prefix))` for `#[config_section]` fields
- Panics with formatted error listing missing keys, expected types, remediation hints, descriptions

Env-var hints are truthful: the strict `R2E_` overlay maps only `_`→`.`, so a
key containing `-` or `_` (`database.min-idle`, `database.max_idle`) is not
addressable via any env var — those messages point at YAML / `${VAR}`
placeholders. Purely dotted keys name their full working var with the `R2E_`
prefix included (`server.port` → `R2E_SERVER_PORT`); `#[config(env = "VAR")]`
fields hint their exact unprefixed var. `MissingKeyError::env_hint` is
`Option<String>` (`None` = not env-reachable).

Manual: `validate_keys(config, &[("source", "key", "type")])` → `Vec<MissingKeyError>`.

### `load_config` reports every missing key at once

`load_config::<C>()` is a type-state transition and cannot return a `Result`, so
its failures are parked on the builder (`record_boot_error`, first wins) and
surface from `try_build_state()` — `build_state()` panics with the same
rendered report. That already covered a missing/malformed config **file**; typed
sections now take the same route:

```rust
// r2e-core/src/builder/nostate.rs
let section_errors = C::validate(&config);      // aggregated, metadata-driven
if section_errors.is_empty() {
    C::register(&config, &mut registry)         // construct + provide children
} else {
    record_boot_error(BeanError::MissingConfigKeys(ConfigValidationError { .. }))
}
```

`LoadableConfig` gained `fn validate(&R2eConfig) -> Vec<MissingKeyError>`
alongside `register` (`()` → empty; the blanket `T: ConfigProperties` impl →
`validate_section::<T>(config, None)`). Validating **before** construction is
the point: `from_config` short-circuits on the first `NotFound`, so a five-key
gap used to take five boots to fix. `register` is deliberately skipped when
validation fails — it would fail on the very first of those keys — and
`try_build_state()` returns the recorded error before a single bean is
constructed, so the unprovided typed slot is never observed.

This is the fix for apps hand-rolling a `build_settings()` helper purely to get
"all missing keys at once"; they can delete it. Tests:
`r2e-core/tests/config/validation.rs`.

---

## Well-known Config Keys

### Server

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `server.host` | `String` | `"0.0.0.0"` | Bind host for TCP and QUIC |
| `server.port` | `u16` | `3000` | TCP port |
| `server.public-url` | `String` | — | The app's canonical external origin (`https://api.example.com` — scheme + host, no trailing slash). Framework-wide convention key read as a plain config value (no r2e-core code binds it); consumers: `r2e-mcp` derives the OAuth resource URI (`{server.public-url}{mcp.path}`) and the DCR-shim registration endpoint from it. Never derived from `Host`/`X-Forwarded-*` headers (attacker-controlled). |
| `server.tcp_nodelay` | `bool` | `true` | Set `TCP_NODELAY` on every accepted TCP connection. Disabling Nagle's algorithm reduces latency on small responses at the cost of slightly higher network overhead. |
| `server.drain-timeout` | `Duration` | `30s` | Ceiling on the HTTP drain at graceful shutdown (in-flight requests after the listener stops accepting), measured from cancellation. Integer = seconds, string carries a unit (`"500ms"`, `"2m"`). `AppBuilder::drain_timeout(d)` / `drain_timeout_unbounded()` win over this key; an unparseable value fails the boot. Kebab key → not addressable via `R2E_`. See `docs/features/22-serve-lifecycle.md`. |
| `server.workers` | `usize` \| `"per-core"` | *(absent → single listener)* | SO_REUSEPORT sharded serving: `N` worker threads, each a `current_thread` runtime with its own listener on the same address. `"per-core"` = `available_parallelism()`. `0`/negative/unknown string → error. Unix only (excl. solaris/illumos/cygwin). Unsupported with `dev-reload` (ignored, warns). See `docs/features/19-sharded-serving.md`. |
| `server.quic.port` | `u16` | — | UDP port for QUIC/HTTP3 (enables QUIC when set) |
| `server.quic.cert` | `String` | — | PEM certificate chain path (required with `quic.port`) |
| `server.quic.key` | `String` | — | PEM private key path (required with `quic.port`) |
| `server.quic.alt_svc_max_age` | `u32` | `3600` | Alt-Svc header max-age in seconds |

### CORS (`Cors::new()`, r2e-core builtin)

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `cors.enabled` | `bool` | `true` | `false` installs no CORS layer at all (also skips `Cors::custom(layer)`). |
| `cors.allowed-origins` | `Vec<String>` | — | `"*"`, `scheme://host`, `scheme://host:port` or `scheme://host:*` (any port on that host; IPv6 brackets allowed). Every entry is validated at boot (`r2e_http::layers::validate_origin`); a malformed one (path, query, missing scheme, empty host, bad port) fails the boot naming it. Tier: builder setter (`allowed_origins(..)`, `permissive()` = `["*"]`) > this key > `default_origin(s)`. Nothing set: permissive + `warn!` under profile `dev`, boot error otherwise. An empty list is always an error. `${VAR}` = one entry (no comma split). |
| `cors.allowed-methods` | `Vec<String>` | any | HTTP methods (case-insensitive, parsed with `Method::from_bytes`); invalid → boot error. |
| `cors.allowed-headers` | `Vec<String>` | any | Request header names (`HeaderName`); invalid → boot error. |
| `cors.expose-headers` | `Vec<String>` | — | `Access-Control-Expose-Headers`. |
| `cors.allow-credentials` | `bool` | `false` | `true` with `*` origins, or with unset methods / headers, is a boot error (tower-http panics at request time on that combination). |
| `cors.max-age` | `Duration` | — | `Access-Control-Max-Age`; integer seconds or `"2h"`. Kebab keys → not addressable via `R2E_`. |

The same origin grammar and matcher (`r2e_http::layers::{validate_origin,
origin_allowed, allow_origins}`) back `mcp.allowed-origins` and
`mcp.cors.allowed-origins`.

### OpenAPI (`OpenApiPlugin`, r2e-openapi)

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `openapi.enabled` | `bool` | `true` | `false` mounts neither `/openapi.json` nor `/docs` (hide the spec in prod). |
| `openapi.title` | `String` | `"API"` | `info.title`; `OpenApiPlugin::new(cfg)` wins. |
| `openapi.version` | `String` | `"0.0.0"` | `info.version`; `new(cfg)` wins. |
| `openapi.description` | `String` | — | `info.description`; used when `new(cfg)` left it unset. |
| `openapi.docs-ui` | `bool` | `false` | Serve Swagger UI at `/docs`; `new(cfg)` wins (its `docs_ui` is explicit, default `false`). |

### Background services

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `services.enabled` | `bool` | `true` | Global background-service switch. `false` keeps every `ServiceComponent` out of `run()`, on both spawn paths, and composes with the per-service `#[service(enabled = "…")]` gate (a service runs only when both say yes). It skips **only** `run()`: registration, dependency resolution, `from_context` and the service's `#[config]`/`#[config_section]` validation stay unconditional, so a boot with services off still fails on a broken service configuration. Typically set in `application-test.yaml`. Constant: `r2e_core::runtime::service::SERVICES_ENABLED_KEY`. See `docs/claude/executor.md`. |

---

## Reference

### ConfigError

```rust
enum ConfigError {
    NotFound(String),
    TypeMismatch { key: String, expected: &'static str },
    Load(String),
    Deserialize { key: String, message: String },  // serde deserialization (FromConfigValue derive)
    Validation(Vec<ConfigValidationDetail>),
}
```

### PropertyMeta

```rust
struct PropertyMeta {
    key: String,              // relative ("pool_size")
    full_key: String,         // absolute ("app.database.pool_size")
    type_name: &'static str,
    required: bool,
    default_value: Option<String>,
    description: Option<String>,
    env_var: Option<String>,
    is_section: bool,
    resolvable: fn(&R2eConfig, &PropertyMeta) -> bool,  // generated presence oracle
    validate_nested: Option<fn(&R2eConfig, &PropertyMeta) -> Vec<MissingKeyError>>,  // generated section recursion
}
```

`resolvable` is chosen by the derive alongside `from_config` and mirrors its
explicit-value sources (config map → custom `#[config(env)]` var; `has_prefix`
for sections). `validate_section` consumes it via `meta.is_resolvable(config)`
instead of re-implementing resolution. Non-section properties use
`PropertyMeta::standard_sources`, which reads `full_key`/`env_var` as data so
the probe can't desync from the fields; manual `PropertyMeta` constructions
should use it too.

`validate_nested` is `Some` only on `is_section` properties: it recurses with
`validate_section_keys::<Child>` under `full_key`, so ALL nested missing
required keys are reported in one phase-1 pass with full metadata (instead of
the phase-2 `from_config` probe short-circuiting on the first `NotFound`).
The recursion is metadata-only — it never constructs sections; the single
`from_config` probe stays at the top level in `validate_section`. The derive
bakes the presence semantics next to `from_config`: mandatory section →
recurse unconditionally; `Option` / `#[config(section, default)]` → only when
present (the section `resolvable` oracle, `has_prefix`); map section → once
per `sub_keys` entry. Manual `PropertyMeta` constructions may use `None` (no
nested reporting).

### Built-in ConfigProperties types

`TracingConfig` (in `r2e-core::runtime::tracing_config`, re-exported at the root, `#[non_exhaustive]`, prefix `tracing`) — the process-global log subscriber. `build_state()` / `try_build_state()` / `with_state()` bind it from the loaded config (profile overlay and `R2E_*` env overlay included; defaults when the app loaded no config) and install the subscriber once, as their first step — there is no other install path (no plugin, no `init_tracing*`, no `tracing = …` macro argument; see `docs/migration/tracing-single-path.md`). `ObservabilityConfig` does not embed it: the `Observability` plugin contributes layers to the one subscriber configured here. `JsonLogConfig` (prefix `tracing.json`, `#[non_exhaustive]`) is its nested `json` field (`#[config(section, default)]`).

| Key | Type | Default | Description |
|---|---|---|---|
| `tracing.enabled` | `bool` | `true` | `false`: R2E installs nothing, drops the boot-log buffer and ignores contributed layers (the app owns the subscriber, or wants none). `R2E_TRACING_ENABLED=false`. |
| `tracing.console` | `bool` | `true` | `false`: no built-in console layer; layers contributed with `.tracing_layer(..)` still run (a custom console). `R2E_TRACING_CONSOLE=false`. |
| `tracing.filter` | `String` | `"info"` | `EnvFilter` directives. `RUST_LOG`, when set and valid, wins. An invalid directive falls back to `info` with one ERROR. `R2E_TRACING_FILTER`. |
| `tracing.format` | `pretty` \| `json` | `pretty` | Console line format. `R2E_TRACING_FORMAT=json`. |
| `tracing.target` | `bool` | subscriber default (on) | Print the target. |
| `tracing.level` | `bool` | subscriber default (on) | Print the level. |
| `tracing.thread-ids` / `tracing.thread-names` | `bool` | off | Thread id / name. |
| `tracing.file` / `tracing.line-number` | `bool` | off | Source file / line. |
| `tracing.ansi` | `bool` | unset → on only when stdout is a terminal | ANSI colours. |
| `tracing.span-events` | `none` \| `new` \| `close` \| `active` \| `full` | `close` | Span lifecycle events to log. |
| `tracing.json.flatten` | `bool` | `false` | One flat object per event (fields at the top level, `span`/`spans`) instead of `tracing-subscriber`'s nested `"fields":{..}`. `R2E_TRACING_JSON_FLATTEN=true` works. |
| `tracing.json.message-key` | `String` | `"message"` | Key of the message in a flat line (`_msg` for VictoriaLogs); the target when the event has none. |
| `tracing.json.current-span` | `bool` | `true` | Add `"span": {"name":..,<fields>}` (the event's span). |
| `tracing.json.span-list` | `bool` | `true` | Add `"spans": [..]`, root first. |

The `json.*` keys are only read under `format: json`. **Env overrides:** the `R2E_` overlay is strict (`_` → `.` only), so single-word keys bind (`R2E_TRACING_ENABLED`, `R2E_TRACING_CONSOLE`, `R2E_TRACING_FILTER`, `R2E_TRACING_FORMAT`, `R2E_TRACING_ANSI`, `R2E_TRACING_JSON_FLATTEN`) but kebab keys (`thread-ids`, `line-number`, `span-events`, `json.message-key`, `json.current-span`, `json.span-list`) cannot be set through it — use YAML, a profile file, or a `${VAR}` placeholder (`message-key: "${LOG_MESSAGE_KEY:message}"`).

**Profiles:** the section is read from the loaded config like any other, so `application-<profile>.yaml` applies; `TestApp::boot*` forces the `test` profile, so `application-test.yaml` configures the test subscriber (`tracing: { enabled: false }` quiets a whole test binary).

**Invalid section:** an invalid `tracing:` section (including `tracing.json`) does not abort the boot — the built-in defaults are installed and one ERROR names the problem.

Reserved flat-JSON keys (`<message-key>`, `timestamp`, `level`, `target`, `thread_id`, `thread_name`, `file`, `line`, `span`, `spans`) overwrite an event field or `LogFields` entry of the same name. Install sequence, boot-log buffer and layers: `docs/claude/subsystems.md` § Tracing.

Related enums: `LogFormat` (`pretty` / `json`), `SpanEvents` (`none` / `new` / `close` / `active` / `full`). Both derive `FromConfigValue` via serde.

### Prelude exports

`R2eConfig`, `ConfigProperties`, `ConfigValue`, `ConfigError`, `ConfigValidationDetail`, `FromConfigValue`, `FromConfigValue` (derive macro), `NoChildren`, `PropertyMeta`, `SerdeConfig`, `deserialize_value`, `SecretResolver`, `DefaultSecretResolver`, `ConfigProvider`, `ConfigProviderContext`, `ConfigWatchContext`, `ConfigUpdateSink`, `LiveConfig`, `LiveConfigRegistry`, `LiveConfigReceiver`, `LiveConfigSnapshot`, `TracingConfig`, `LogFormat`, `SpanEvents`.
