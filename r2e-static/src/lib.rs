//! Embedded static file serving with SPA support for R2E.
//!
//! This crate provides an [`EmbeddedFrontend`] plugin that serves static files
//! embedded in the binary via [`rust_embed`], with optional SPA fallback support.
//!
//! # Features
//!
//! - **SPA fallback** — unknown routes serve `index.html` (configurable)
//! - **ETag + 304** — conditional requests via `If-None-Match`
//! - **Pre-compressed variants** — serves `.br`/`.gz` based on `Accept-Encoding`
//! - **Range requests** — `206 Partial Content` for byte-range requests
//! - **Immutable cache** — hashed assets get long-lived cache headers
//! - **SPA-aware caching** — fallback file defaults to `no-cache`
//!
//! # Quick start
//!
//! ```ignore
//! #[derive(rust_embed::Embed)]
//! #[folder = "frontend/dist"]
//! struct Assets;
//!
//! app.plugin(EmbeddedFrontend::new::<Assets>())
//! ```
//!
//! # Builder API
//!
//! ```ignore
//! app.plugin(EmbeddedFrontend::builder::<Assets>()
//!     .exclude_prefix("api/")
//!     .immutable_prefix("assets/")
//!     .spa_fallback(true)
//!     .fallback_file("index.html")
//!     .compression(true)
//!     .build())
//! ```

mod protocol;

use std::borrow::Cow;
use std::sync::Arc;

use r2e_core::http::header::{
    HeaderMap, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_ENCODING,
    CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE, VARY,
};
use r2e_core::http::response::IntoResponse;
use r2e_core::http::{Body, Response, StatusCode};
pub use rust_embed;

use protocol::{accepts_encoding, bytes_to_hex, etag_matches, parse_byte_range};

// ── File server abstraction ────────────────────────────────────────────────

/// Data returned by a [`FileServer`] for a given path.
pub struct EmbeddedFileData {
    /// The file contents — either borrowed (compile-time embed) or owned.
    pub data: Cow<'static, [u8]>,
    /// Optional SHA-256 hash of the file contents (for ETag).
    pub hash: Option<String>,
}

/// Object-safe trait abstracting over `rust_embed::Embed`.
pub trait FileServer: Send + Sync + 'static {
    /// Retrieve a file by its embedded path.
    fn get_file(&self, path: &str) -> Option<EmbeddedFileData>;
}

/// Adapter that wraps a `rust_embed::Embed` type into a [`FileServer`].
struct EmbedAdapter<E: rust_embed::Embed>(std::marker::PhantomData<E>);

impl<E: rust_embed::Embed + Send + Sync + 'static> FileServer for EmbedAdapter<E> {
    fn get_file(&self, path: &str) -> Option<EmbeddedFileData> {
        let file = E::get(path)?;
        let hash = Some(bytes_to_hex(&file.metadata.sha256_hash()));
        Some(EmbeddedFileData {
            data: file.data,
            hash,
        })
    }
}

// ── Configuration & Builder ────────────────────────────────────────────────

/// Plugin that serves embedded static files: as the application's fallback,
/// or nested under a [`base_path`](EmbeddedFrontendBuilder::base_path).
///
/// See module-level docs for usage, and [`StaticFiles`] to serve the same
/// files from a controller (guards, interceptors, identity).
pub struct EmbeddedFrontend {
    file_server: Box<dyn FileServer>,
    config: StaticConfig,
}

#[derive(Clone)]
struct StaticConfig {
    excluded_prefixes: Vec<String>,
    spa_fallback: bool,
    fallback_file: String,
    fallback_cache_control: String,
    immutable_prefix: Option<String>,
    immutable_cache_control: String,
    default_cache_control: String,
    base_path: Option<String>,
    compression: bool,
}

impl Default for StaticConfig {
    fn default() -> Self {
        Self {
            excluded_prefixes: vec!["api/".to_string()],
            spa_fallback: true,
            fallback_file: "index.html".to_string(),
            fallback_cache_control: "no-cache".to_string(),
            immutable_prefix: Some("assets/".to_string()),
            immutable_cache_control: "public, max-age=31536000, immutable".to_string(),
            default_cache_control: "public, max-age=3600".to_string(),
            base_path: None,
            compression: true,
        }
    }
}

impl EmbeddedFrontend {
    /// Create a new plugin with default settings.
    ///
    /// Defaults: SPA fallback on, `api/` excluded, `assets/` immutable, compression on.
    pub fn new<E: rust_embed::Embed + Send + Sync + 'static>() -> Self {
        Self {
            file_server: Box::new(EmbedAdapter::<E>(std::marker::PhantomData)),
            config: StaticConfig::default(),
        }
    }

    /// Start building a plugin with custom configuration.
    pub fn builder<E: rust_embed::Embed + Send + Sync + 'static>() -> EmbeddedFrontendBuilder {
        EmbeddedFrontendBuilder {
            file_server: Box::new(EmbedAdapter::<E>(std::marker::PhantomData)),
            config: StaticConfig::default(),
        }
    }
}

/// Builder for [`EmbeddedFrontend`] with custom configuration.
pub struct EmbeddedFrontendBuilder {
    file_server: Box<dyn FileServer>,
    config: StaticConfig,
}

impl EmbeddedFrontendBuilder {
    /// Add a path prefix to exclude from static serving (returns 404 immediately).
    ///
    /// By default `api/` is excluded. Call this to add more prefixes.
    /// To clear the default, call [`clear_excluded_prefixes`](Self::clear_excluded_prefixes) first.
    pub fn exclude_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.config.excluded_prefixes.push(prefix.into());
        self
    }

    /// Remove all excluded prefixes (including the default `api/`).
    pub fn clear_excluded_prefixes(mut self) -> Self {
        self.config.excluded_prefixes.clear();
        self
    }

    /// Enable or disable SPA fallback (default: `true`).
    ///
    /// When enabled, requests that don't match any file are served
    /// the `fallback_file` (default `index.html`) instead of 404.
    pub fn spa_fallback(mut self, enabled: bool) -> Self {
        self.config.spa_fallback = enabled;
        self
    }

    /// Set the fallback file for SPA mode (default: `"index.html"`).
    pub fn fallback_file(mut self, file: impl Into<String>) -> Self {
        self.config.fallback_file = file.into();
        self
    }

    /// Set the `Cache-Control` header for SPA fallback responses (default: `"no-cache"`).
    ///
    /// The fallback file (typically `index.html`) should not be cached aggressively
    /// since it references hashed assets that may change on deploy.
    pub fn fallback_cache_control(mut self, value: impl Into<String>) -> Self {
        self.config.fallback_cache_control = value.into();
        self
    }

    /// Set the prefix for files that get immutable cache headers (default: `"assets/"`).
    ///
    /// Pass `None` to disable immutable caching.
    pub fn immutable_prefix(mut self, prefix: impl Into<Option<String>>) -> Self {
        self.config.immutable_prefix = prefix.into();
        self
    }

    /// Set the `Cache-Control` header for immutable files.
    ///
    /// Default: `"public, max-age=31536000, immutable"`.
    pub fn immutable_cache_control(mut self, value: impl Into<String>) -> Self {
        self.config.immutable_cache_control = value.into();
        self
    }

    /// Set the default `Cache-Control` header for non-immutable files.
    ///
    /// Default: `"public, max-age=3600"`.
    pub fn default_cache_control(mut self, value: impl Into<String>) -> Self {
        self.config.default_cache_control = value.into();
        self
    }

    /// Enable or disable pre-compressed file serving (default: `true`).
    ///
    /// When enabled, the server looks for `.br` (Brotli) and `.gz` (gzip) variants
    /// of each requested file and serves them when the client supports the encoding.
    pub fn compression(mut self, enabled: bool) -> Self {
        self.config.compression = enabled;
        self
    }

    /// Mount the static files under a sub-path (e.g. `"/docs"`).
    ///
    /// The base path is stripped before looking up files. A leading `/` is
    /// added and trailing ones are dropped; `"/"` (or `""`) mounts at the root,
    /// as if no base path were set.
    pub fn base_path(mut self, path: impl Into<String>) -> Self {
        self.config.base_path = normalize_base_path(&path.into());
        self
    }

    /// Build the [`EmbeddedFrontend`] plugin.
    pub fn build(self) -> EmbeddedFrontend {
        EmbeddedFrontend {
            file_server: self.file_server,
            config: self.config,
        }
    }
}

/// `/segment[/segment]`, or `None` for the root (`"/"`, `""`).
fn normalize_base_path(path: &str) -> Option<String> {
    let trimmed = path.trim_matches('/');
    (!trimmed.is_empty()).then(|| format!("/{trimmed}"))
}

// ── Static file handler ────────────────────────────────────────────────────

struct StaticFileHandler {
    file_server: Box<dyn FileServer>,
    config: StaticConfig,
}

impl StaticFileHandler {
    fn serve(&self, path: &str, req_headers: &HeaderMap) -> Response {
        let clean = path.trim_start_matches('/');

        for prefix in &self.config.excluded_prefixes {
            if clean.starts_with(prefix.as_str()) {
                return not_found();
            }
        }

        if let Some(resp) = self.try_serve_file(clean, req_headers, None) {
            return resp;
        }

        if clean.is_empty() || clean.ends_with('/') {
            let index_path = format!("{}index.html", clean);
            if let Some(resp) = self.try_serve_file(&index_path, req_headers, None) {
                return resp;
            }
        }

        if self.config.spa_fallback
            && let Some(resp) = self.try_serve_file(
                &self.config.fallback_file,
                req_headers,
                Some(&self.config.fallback_cache_control),
            )
        {
            return resp;
        }

        not_found()
    }

    fn resolve_file(
        &self,
        path: &str,
        req_headers: &HeaderMap,
    ) -> Option<(EmbeddedFileData, Option<&'static str>)> {
        if self.config.compression
            && let Some(accept) = req_headers.get(ACCEPT_ENCODING)
            && let Ok(accept_str) = accept.to_str()
        {
            if accepts_encoding(accept_str, "br") {
                let br_path = format!("{}.br", path);
                if let Some(file) = self.file_server.get_file(&br_path) {
                    return Some((file, Some("br")));
                }
            }
            if accepts_encoding(accept_str, "gzip") {
                let gz_path = format!("{}.gz", path);
                if let Some(file) = self.file_server.get_file(&gz_path) {
                    return Some((file, Some("gzip")));
                }
            }
        }

        self.file_server.get_file(path).map(|f| (f, None))
    }

    /// Attach headers shared across 304, 206, and 200 static responses.
    fn apply_common_headers(
        &self,
        mut response: Response,
        cache_control: &str,
        etag: Option<&str>,
    ) -> Response {
        let headers = response.headers_mut();
        headers.insert(CACHE_CONTROL, HeaderValue::from_str(cache_control).unwrap());
        if let Some(etag_val) = etag {
            headers.insert(ETAG, HeaderValue::from_str(etag_val).unwrap());
        }
        if self.config.compression {
            headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
        }
        response
    }

    fn try_serve_file(
        &self,
        path: &str,
        req_headers: &HeaderMap,
        cache_override: Option<&str>,
    ) -> Option<Response> {
        let (file, encoding) = self.resolve_file(path, req_headers)?;

        let mime = mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();

        let is_immutable = self
            .config
            .immutable_prefix
            .as_ref()
            .is_some_and(|prefix| path.starts_with(prefix.as_str()));

        let cache_control = cache_override.unwrap_or(if is_immutable {
            &self.config.immutable_cache_control
        } else {
            &self.config.default_cache_control
        });

        let etag = file.hash.as_ref().map(|h| format!("\"{}\"", h));

        // 304 Not Modified
        if let Some(ref etag_val) = etag
            && let Some(inm) = req_headers.get(IF_NONE_MATCH)
            && let Ok(inm_str) = inm.to_str()
            && (inm_str == "*" || etag_matches(inm_str, etag_val))
        {
            let response = Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .unwrap()
                .into_response();
            return Some(self.apply_common_headers(response, cache_control, Some(etag_val)));
        }

        let data_len = file.data.len() as u64;

        // Range requests (skip for compressed responses)
        if encoding.is_none()
            && let Some(range_hdr) = req_headers.get(RANGE)
            && let Ok(range_str) = range_hdr.to_str()
        {
            return Some(match parse_byte_range(range_str, data_len) {
                Some(range) => {
                    let start = range.start as usize;
                    let end = range.end_inclusive as usize;
                    let slice = file.data[start..=end].to_vec();
                    let content_range = format!(
                        "bytes {}-{}/{}",
                        range.start, range.end_inclusive, data_len,
                    );
                    let response = Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(CONTENT_TYPE, &mime)
                        .header(CONTENT_LENGTH, slice.len().to_string())
                        .header(CONTENT_RANGE, content_range)
                        .header(ACCEPT_RANGES, "bytes")
                        .body(Body::from(slice))
                        .unwrap()
                        .into_response();
                    self.apply_common_headers(response, cache_control, etag.as_deref())
                }
                None => range_not_satisfiable(data_len),
            });
        }

        // Full 200 response
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, mime)
            .header(CONTENT_LENGTH, data_len.to_string());

        if encoding.is_none() {
            builder = builder.header(ACCEPT_RANGES, "bytes");
        }

        if let Some(enc) = encoding {
            builder = builder.header(CONTENT_ENCODING, enc);
        }

        let response = builder.body(Body::from(file.data)).unwrap().into_response();
        Some(self.apply_common_headers(response, cache_control, etag.as_deref()))
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

fn range_not_satisfiable(file_size: u64) -> Response {
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header(CONTENT_RANGE, format!("bytes */{}", file_size))
        .body(Body::empty())
        .unwrap()
        .into_response()
}

// ── Injectable bean ────────────────────────────────────────────────────────

/// The embedded files of `E` as a bean: what a controller injects to serve a
/// frontend from its own routes, with its own guards and interceptors.
///
/// [`EmbeddedFrontend`] is the short path for a frontend nobody guards. As
/// soon as the pages need a guard built from beans, a per-route interceptor or
/// an identity, serve them from a controller instead:
///
/// ```ignore
/// #[controller(path = "/console")]
/// pub struct ConsoleController {
///     #[inject] files: StaticFiles<Assets>,
/// }
///
/// #[routes]
/// #[guard(ConsoleEnabled::spec())]            // a guard with `#[inject]` fields
/// impl ConsoleController {
///     #[get("/")]
///     async fn index(&self, headers: HeaderMap) -> Response {
///         self.files.serve("", &headers)
///     }
///
///     #[get("/{*path}")]
///     async fn file(&self, Path(path): Path<String>, headers: HeaderMap) -> Response {
///         self.files.serve(&path, &headers)
///     }
/// }
///
/// AppBuilder::new()
///     .provide(StaticFiles::<Assets>::new())
///     .build_state().await
///     .register_controller::<ConsoleController>()
/// ```
///
/// Like any controller prefix, `/console` is matched and `/console/` is not:
/// install the `NormalizePath` plugin so that the trailing slash reaches the
/// `"/"` route.
///
/// The type parameter is what tells two frontends apart in the bean graph:
/// `StaticFiles<Console>` and `StaticFiles<Docs>` are two beans. Cloning is
/// one `Arc` clone.
pub struct StaticFiles<E> {
    handler: Arc<StaticFileHandler>,
    _assets: std::marker::PhantomData<fn() -> E>,
}

impl<E> Clone for StaticFiles<E> {
    fn clone(&self) -> Self {
        Self {
            handler: self.handler.clone(),
            _assets: std::marker::PhantomData,
        }
    }
}

impl<E: rust_embed::Embed + Send + Sync + 'static> Default for StaticFiles<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: rust_embed::Embed + Send + Sync + 'static> StaticFiles<E> {
    /// The files of `E` with the default settings of [`EmbeddedFrontend::new`].
    pub fn new() -> Self {
        Self::configured(|builder| builder)
    }

    /// The files of `E` with custom settings — the options of
    /// [`EmbeddedFrontendBuilder`]:
    ///
    /// ```ignore
    /// StaticFiles::<Assets>::configured(|files| files.spa_fallback(false))
    /// ```
    ///
    /// `base_path` has no effect here: the prefix is the controller's.
    pub fn configured(
        configure: impl FnOnce(EmbeddedFrontendBuilder) -> EmbeddedFrontendBuilder,
    ) -> Self {
        let frontend = configure(EmbeddedFrontend::builder::<E>()).build();
        Self {
            handler: Arc::new(frontend.into_handler()),
            _assets: std::marker::PhantomData,
        }
    }

    /// Answer a request for `path`, relative to where the files are mounted
    /// (a leading `/` is ignored; `""` is the index).
    ///
    /// `headers` are the request's: they drive `304 Not Modified`
    /// (`If-None-Match`), `206 Partial Content` (`Range`) and the choice of a
    /// pre-compressed variant (`Accept-Encoding`). A file that does not exist
    /// is the SPA fallback when it is on, a `404` otherwise.
    pub fn serve(&self, path: &str, headers: &HeaderMap) -> Response {
        self.handler.serve(path, headers)
    }
}

// ── Nestable Routes ────────────────────────────────────────────────────────

impl EmbeddedFrontend {
    /// Produce a standalone [`Routes`](r2e_core::http::Routes) whose fallback
    /// serves the files, for a caller that mounts it by hand.
    ///
    /// SPA fallback, ETag, cache headers, and MIME detection all work in nested
    /// mode. The `base_path` config is ignored — path stripping is handled by
    /// `Routes::nest`.
    ///
    /// `Routes::nest("/ui", frontend.into_routes())` answers `/ui` and
    /// `/ui/...` but **not** `/ui/`: a nested router is never handed the bare
    /// trailing slash. Use [`mount`](Self::mount), which routes it too.
    pub fn into_routes(self) -> r2e_core::http::Routes {
        fallback_routes(Arc::new(self.into_handler()))
    }

    /// The files mounted under `prefix`, as a fragment for
    /// `register_routes` (or a plugin's `RoutesContext::register_routes`):
    /// `<prefix>`, `<prefix>/` and everything below are served, nothing
    /// outside the prefix is touched, and the application's fallback stays
    /// free.
    ///
    /// `prefix` is normalized like [`base_path`](EmbeddedFrontendBuilder::base_path),
    /// which this call overrides; `"/"` gives [`into_routes`](Self::into_routes).
    /// This is what the plugin installs when a `base_path` is set.
    pub fn mount(self, prefix: &str) -> r2e_core::http::Routes {
        let handler = Arc::new(self.into_handler());
        match normalize_base_path(prefix) {
            Some(prefix) => mounted_routes(&prefix, handler),
            None => fallback_routes(handler),
        }
    }

    fn into_handler(self) -> StaticFileHandler {
        StaticFileHandler {
            file_server: self.file_server,
            config: self.config,
        }
    }
}

/// A router whose only content is a fallback serving `handler`. Nested under
/// a prefix, the fallback stays local to that prefix; merged at the root, it
/// is the application's.
fn fallback_routes(handler: Arc<StaticFileHandler>) -> r2e_core::http::Routes {
    r2e_core::http::Routes::new().fallback(
        move |_: (), req: r2e_core::http::Request| async move {
            handler.serve(req.uri().path(), req.headers())
        },
    )
}

/// `handler` under `prefix` (normalized: `/segment[/segment]`).
///
/// A nested router receives `<prefix>` and `<prefix>/...`, but not the bare
/// `<prefix>/` — the address a browser shows for the index — so that one is
/// routed explicitly.
fn mounted_routes(prefix: &str, handler: Arc<StaticFileHandler>) -> r2e_core::http::Routes {
    let index = handler.clone();
    r2e_core::http::Routes::new()
        .route(
            &format!("{prefix}/"),
            r2e_core::http::routing::any(move |_: (), req: r2e_core::http::Request| {
                let index = index.clone();
                async move { index.serve("", req.headers()) }
            }),
        )
        .nest(prefix, fallback_routes(handler))
}

// ── Plugin implementation ──────────────────────────────────────────────────

impl r2e_core::plugin::Plugin for EmbeddedFrontend {
    type Provided = ();
    type Deps = ();
    type Config = ();
    type Controllers = ();

    /// Mounts the files as a Routes-stage router effect, **inside** the layer
    /// stack: static responses go through the same tracing, metrics and
    /// catch-panic layers controller routes do, whatever the install order.
    ///
    /// - Without a `base_path`, the files are the application's fallback. The
    ///   router allows a single one: combining the plugin with a controller
    ///   `#[fallback]` is a boot-time panic.
    /// - With a `base_path`, the files are nested under it and nothing else is
    ///   touched: a request outside the prefix keeps the framework `404` (and
    ///   the application's error envelope), and a controller `#[fallback]`
    ///   can live next to the plugin.
    async fn build(
        self,
        _deps: Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut r2e_core::plugin::PluginBuildContext,
    ) -> Result<Self::Provided, r2e_core::plugin::PluginBuildError> {
        let base_path = self.config.base_path.clone().unwrap_or_default();
        let files = self.mount(&base_path);
        ctx.after_routes(move |routes| routes.register_routes(files));

        Ok(())
    }
}
