# Static Files

R2E can serve static files embedded directly in your binary using the `r2e-static` crate (the facade's `static` feature, re-exported as `r2e::r2e_static`). The `EmbeddedFrontend` plugin wraps [rust_embed](https://docs.rs/rust-embed) and provides SPA fallback support, cache control headers, and prefix-based routing out of the box.

## Quick start

Define your asset type with `rust_embed`, then install the plugin:

```rust
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "frontend/dist"]
struct Assets;
```

```rust
AppBuilder::new()
    .plugin(EmbeddedFrontend::new::<Assets>())
    .build_state()
    .await
    .serve("0.0.0.0:3000")
    .await;
```

With the defaults, this gives you:

- SPA fallback enabled (unmatched routes serve `index.html`)
- `api/` prefix excluded (API routes pass through normally)
- Files under `assets/` served with immutable cache headers
- All other files served with a 1-hour cache

## Builder pattern

Use `EmbeddedFrontend::builder()` for full control:

```rust
AppBuilder::new()
    .plugin(
        EmbeddedFrontend::builder::<Assets>()
            .spa_fallback(true)
            .fallback_file("index.html")
            .exclude_prefix("api/")
            .exclude_prefix("ws/")
            .immutable_prefix(Some("assets/".to_string()))
            .immutable_cache_control("public, max-age=31536000, immutable")
            .default_cache_control("public, max-age=3600")
            .base_path("/app")
            .build()
    )
    .build_state()
    .await
    .serve("0.0.0.0:3000")
    .await;
```

### Builder methods

| Method | Default | Description |
|--------|---------|-------------|
| `spa_fallback(bool)` | `true` | When enabled, requests that don't match any file are served the fallback file instead of returning 404. |
| `fallback_file(impl Into<String>)` | `"index.html"` | The file served for unmatched routes in SPA mode. |
| `exclude_prefix(impl Into<String>)` | `"api/"` | Adds a path prefix that should bypass static serving and return 404. Call multiple times to add more. |
| `clear_excluded_prefixes()` | -- | Removes all excluded prefixes, including the default `api/`. |
| `immutable_prefix(impl Into<Option<String>>)` | `Some("assets/")` | Files under this prefix receive immutable cache headers. Pass `None` to disable. |
| `immutable_cache_control(impl Into<String>)` | `"public, max-age=31536000, immutable"` | The `Cache-Control` header value for files matching the immutable prefix. |
| `default_cache_control(impl Into<String>)` | `"public, max-age=3600"` | The `Cache-Control` header value for all other files. |
| `fallback_cache_control(impl Into<String>)` | `"no-cache"` | The `Cache-Control` header value for SPA fallback responses. The fallback file references hashed assets, so it should not be cached aggressively. |
| `compression(bool)` | `true` | When enabled, serves pre-compressed `.br` (Brotli) / `.gz` (gzip) variants of a file when the client's `Accept-Encoding` allows. |
| `base_path(impl Into<String>)` | None | Mount static files under a sub-path (e.g. `"/docs"`). The frontend then answers only under that prefix and no longer is the application's fallback. |

## How it works

`EmbeddedFrontend` installs itself as the application's **fallback handler** (or, with a `base_path`, as the fallback of that prefix only). This means your API routes always take priority -- the static file handler only runs when no other route matches.

The request resolution order is:

1. **Excluded prefixes** -- if the path starts with an excluded prefix (e.g. `api/`), return 404 immediately.
2. **Exact file match** -- look up the path in the embedded assets.
3. **Directory index** -- for paths ending in `/` (or the root), try appending `index.html`.
4. **SPA fallback** -- if enabled, serve the fallback file (default `index.html`).
5. **404** -- nothing matched.

When a file is found, the response includes:

- A `Content-Type` header inferred from the file extension
- A `Cache-Control` header (immutable or default, depending on the path)
- An `ETag` header derived from the file's SHA-256 hash

## rust_embed setup

Add the dependencies to your `Cargo.toml`:

```toml
[dependencies]
r2e = { version = "0.15", features = ["static"] }
rust-embed = "8"   # for the `#[derive(Embed)]` macro
```

Point the `#[folder]` attribute at your frontend build output:

```rust
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "frontend/dist"]
struct Assets;
```

In debug mode, `rust_embed` reads files from disk (so you get live reloading of assets). In release mode, files are compiled into the binary.

## Mounting under a sub-path

Use `base_path` to serve your frontend from a sub-path. The frontend is nested under that prefix, which is stripped before looking up files in the embedded assets:

```rust
EmbeddedFrontend::builder::<Assets>()
    .base_path("/app")
    .build()
```

With this configuration:
- `GET /app` and `GET /app/` serve `index.html`
- `GET /app/assets/main.js` serves `assets/main.js`
- `GET /other` is not the frontend's: it gets the application's 404, or its `#[fallback]` if it has one

## Behind a guard: serving from a controller

A frontend that needs a gate -- an admin console that can be switched off, a
back-office behind a role -- is a group of routes like any other. Provide the
files as a bean, `StaticFiles<Assets>`, and serve them from a controller; the
guards, roles and interceptors of the controller then apply to every file:

```rust
use r2e::prelude::*;
use r2e::r2e_static::StaticFiles;

/// 404 while the console is switched off. `ConsoleSettings` is a bean,
/// injected when the controller is registered.
#[derive(DecoratorBean)]
pub struct ConsoleEnabled {
    #[inject]
    settings: ConsoleSettings,
}

impl<I: Identity> Guard<I> for ConsoleEnabled {
    async fn check(&self, _ctx: &GuardContext<'_, I>) -> Result<(), Rejection> {
        if self.settings.console_enabled() {
            Ok(())
        } else {
            Err(GuardError::new(StatusCode::NOT_FOUND, "not found").into())
        }
    }
}

#[controller(path = "/console")]
pub struct ConsoleController {
    #[inject]
    files: StaticFiles<Assets>,
}

#[routes]
#[guard(ConsoleEnabled::spec())]
impl ConsoleController {
    #[get("/")]
    async fn index(&self, headers: HeaderMap) -> Response {
        self.files.serve("", &headers)
    }

    #[get("/{*path}")]
    async fn file(&self, Path(path): Path<String>, headers: HeaderMap) -> Response {
        self.files.serve(&path, &headers)
    }
}

AppBuilder::new()
    .plugin(NormalizePath)                          // "/console/" reaches the "/" route
    .provide(ConsoleSettings::load())
    .provide(StaticFiles::<Assets>::new())
    .build_state()
    .await
    .register_controller::<ConsoleController>()
```

`serve` does what the plugin does -- file lookup, SPA fallback, cache headers,
`ETag`/304, range requests, pre-compressed variants. Pass the options of the
builder with `StaticFiles::<Assets>::configured(|files| files.spa_fallback(false))`.
The asset type tells two frontends apart, so an app can provide several.

There is no need for `with_layer_fn` or for a state built by hand: the
controller's prefix scopes the routes, and the guard gets its beans from the
graph. For raw `Routes` (to pass to `register_routes`),
`EmbeddedFrontend::builder::<Assets>().build().mount("/console")` returns the
frontend under a prefix, `/console/` included.

## Disabling SPA fallback

For plain static file serving without SPA behavior:

```rust
EmbeddedFrontend::builder::<Assets>()
    .spa_fallback(false)
    .build()
```

Requests for non-existent files will return 404 instead of falling back to `index.html`.

## Complete example

```rust
use r2e::prelude::*;
use r2e::r2e_static::EmbeddedFrontend;
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "frontend/dist"]
struct Assets;

#[r2e::main]
async fn main() {
    AppBuilder::new()
        .plugin(HttpTrace::new())
        .plugin(Health)
        .plugin(
            EmbeddedFrontend::builder::<Assets>()
                .exclude_prefix("api/")
                .exclude_prefix("ws/")
                .immutable_prefix(Some("assets/".to_string()))
                .spa_fallback(true)
                .build()
        )
        .build_state()
        .await
        .serve("0.0.0.0:3000")
        .await;
}
```

> **Note:** `EmbeddedFrontend` mounts its routes as a **Routes**-stage effect, inside the layer stack — static responses go through the same tracing, metrics and panic-catching layers your controllers do, whatever the plugin install order. The router allows a single fallback, so combining a root frontend (no `base_path`) with a controller `#[fallback]` panics at boot.
