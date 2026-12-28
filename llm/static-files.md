---
topic: static-files
features: static
tokens: ~900
requires: plugins
---

## Static Files / SPA

### TL;DR

- Requires feature `static`; install with `.plugin(EmbeddedFrontend::new::<Assets>())` over a `rust_embed` asset type.
- Defaults are already on: SPA fallback, `api/` excluded, `assets/` immutable, ETag/304, range requests, `.br`/`.gz` negotiation.
- Install order is irrelevant (Routes-stage effect). At the root the plugin IS the app's one fallback — do not add a controller `#[fallback]`; with `base_path("/docs")` it only answers under `/docs` and the fallback stays free.
- Use `EmbeddedFrontend::builder::<Assets>()` to change prefixes, cache-control, or `base_path`.
- A frontend behind a guard / role / interceptor: provide `StaticFiles::<Assets>::new()` and serve it from a controller. Never `with_layer_fn` + hand-built state for that.

Requires feature: `static`. Serves `rust_embed` assets with SPA fallback,
ETag/304 conditional requests, range requests, and pre-compressed (`.br`/`.gz`)
variant negotiation — all on by default:

```rust
use r2e::r2e_static::EmbeddedFrontend;

# fn __doc(b: AppBuilder) -> impl Sized { b
.plugin(EmbeddedFrontend::new::<Assets>())        // SPA on, api/ excluded, assets/ immutable
# }
// custom:
# fn __doc2() -> EmbeddedFrontend {
EmbeddedFrontend::builder::<Assets>()
    .spa_fallback(true)                            // serve index.html for unmatched routes
    .exclude_prefix("api/")                        // paths that should 404, not fall back
    .compression(true)                             // negotiate .br/.gz precompressed files
    .base_path("/docs")                            // serve /docs, /docs/ and below only; app keeps its fallback
    .immutable_prefix("assets/".to_string())       // long-lived immutable cache (takes Into<Option<String>>)
    .immutable_cache_control("public, max-age=31536000, immutable")
    .fallback_cache_control("no-cache")            // cache-control for the SPA fallback file
    .build()
# }
// raw Routes for register_routes: EmbeddedFrontend::...build().mount("/ui")
```

### Guarded frontend (controller + `StaticFiles` bean)

The files as a bean: the frontend becomes ordinary controller routes, so
`#[guard] / `#[roles]` / `#[intercept]` / struct identity apply to every file.
`serve` = same lookup, SPA fallback, cache headers, ETag/304, range, `.br`/`.gz`.

```rust
use r2e::r2e_static::StaticFiles;

#[derive(DecoratorBean)]
pub struct ConsoleEnabled {
    #[inject] settings: ConsoleSettings,           // any bean
}

impl<I: Identity> Guard<I> for ConsoleEnabled {
    async fn check(&self, _ctx: &GuardContext<'_, I>) -> Result<(), Rejection> {
        if self.settings.console_enabled { Ok(()) }
        else { Err(GuardError::new(StatusCode::NOT_FOUND, "not found").into()) }
    }
}

#[controller(path = "/console")]
pub struct ConsoleController {
    #[inject] files: StaticFiles<Assets>,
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

# async fn __doc3() -> impl Sized {
AppBuilder::new()
    .plugin(NormalizePath)                         // "/console/" -> the "/" route
    .provide(ConsoleSettings { console_enabled: true })
    .provide(StaticFiles::<Assets>::new())         // or ::configured(|f| f.spa_fallback(false))
    .build_state().await
    .register_controller::<ConsoleController>()
# }
# fn main() {}
```
