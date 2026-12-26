//! The one serve path: a bound listener + [`Routes`] → a running HTTP server.
//!
//! Every serve path in the workspace goes through [`serve`]: the
//! single-listener `run()`, each sharded worker, and the in-process
//! `TestServer`. It owns the hyper accept loop directly over
//! [`hyper_util::server::conn::auto::Builder`] and
//! [`hyper_util::server::graceful::GracefulShutdown`], so HTTP/1 and HTTP/2
//! connection tuning lives in one place with no `axum::serve` indirection
//! (RT-7 / `plans/axum-containment-roadmap.md`, phase A).
//!
//! What it guarantees for every caller:
//!
//! - `ConnectInfo<SocketAddr>` is always installed, so peer-address guards
//!   (`PeerAddr`, per-IP rate limiting) see a client address on every path,
//!   production or test.
//! - `TCP_NODELAY` is applied to each accepted connection when
//!   [`ServeOptions::tcp_nodelay`] is set (`server.tcp_nodelay`, default `true`
//!   in `AppBuilder`). A failure to set it is logged and never fatal.
//! - HTTP/1.1 + HTTP/2 auto-detection with upgrade support (WebSockets on both
//!   HTTP/1.1 and HTTP/2 via `enable_connect_protocol`), plus high-value
//!   protocol knobs on [`ServeOptions`].
//! - Graceful shutdown: the returned future stops accepting once `shutdown`
//!   resolves and completes when the in-flight connections have finished.
//!   Bounding that drain (`drain_timeout`) is the caller's job — `r2e-core`
//!   races this future against the deadline in `bounded_http_drain` — so this
//!   module needs no knowledge of cancel tokens or budgets.
//!
//! The listener is the runtime facade's [`r2e_rt::TcpListener`]: `r2e-rt` sits
//! below `r2e-http` in the dependency graph.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::pin;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tower::Service;

use crate::extract::ConnectInfo;
use crate::{Body, Routes};

/// Per-server knobs for [`serve`].
///
/// Built with [`ServeOptions::default`] / [`ServeOptions::new`] and the
/// chaining setters, so adding a knob later is never a breaking change for
/// callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServeOptions {
    tcp_nodelay: bool,
    http1_keep_alive: bool,
    http1_pipeline_flush: bool,
    http1_header_read_timeout: Option<Duration>,
    http2_adaptive_window: bool,
    http2_max_concurrent_streams: Option<u32>,
    http2_keep_alive_interval: Option<Duration>,
    http2_keep_alive_timeout: Option<Duration>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl ServeOptions {
    /// Default options: `tcp_nodelay = false`, HTTP/1 keep-alive enabled,
    /// HTTP/2 adaptive flow-control window enabled, no header-read or
    /// HTTP/2 keep-alive timeouts enforced by default.
    pub const fn new() -> Self {
        Self {
            tcp_nodelay: false,
            http1_keep_alive: true,
            http1_pipeline_flush: false,
            http1_header_read_timeout: None,
            http2_adaptive_window: true,
            http2_max_concurrent_streams: None,
            http2_keep_alive_interval: None,
            http2_keep_alive_timeout: None,
        }
    }

    /// Set `TCP_NODELAY` on every accepted connection (disables Nagle's
    /// algorithm, which otherwise delays small writes such as chunked bodies
    /// and SSE events). `AppBuilder` reads this from `server.tcp_nodelay`.
    pub const fn tcp_nodelay(mut self, enabled: bool) -> Self {
        self.tcp_nodelay = enabled;
        self
    }

    /// Whether `TCP_NODELAY` is applied to accepted connections.
    pub const fn is_tcp_nodelay(&self) -> bool {
        self.tcp_nodelay
    }

    /// Enable or disable HTTP/1 keep-alive (default: `true`).
    pub const fn http1_keep_alive(mut self, enabled: bool) -> Self {
        self.http1_keep_alive = enabled;
        self
    }

    /// Whether HTTP/1 keep-alive is enabled.
    pub const fn is_http1_keep_alive(&self) -> bool {
        self.http1_keep_alive
    }

    /// Aggressively flush HTTP/1 pipelined responses (default: `false`).
    pub const fn http1_pipeline_flush(mut self, enabled: bool) -> Self {
        self.http1_pipeline_flush = enabled;
        self
    }

    /// Whether HTTP/1 pipeline flush is enabled.
    pub const fn is_http1_pipeline_flush(&self) -> bool {
        self.http1_pipeline_flush
    }

    /// Maximum time to wait for HTTP/1 request headers before closing the
    /// connection (default: `None`, no timeout).
    pub const fn http1_header_read_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.http1_header_read_timeout = timeout;
        self
    }

    /// Configured HTTP/1 header read timeout, if any.
    pub const fn get_http1_header_read_timeout(&self) -> Option<Duration> {
        self.http1_header_read_timeout
    }

    /// Enable or disable HTTP/2 adaptive flow-control window sizing
    /// (default: `true`).
    pub const fn http2_adaptive_window(mut self, enabled: bool) -> Self {
        self.http2_adaptive_window = enabled;
        self
    }

    /// Whether HTTP/2 adaptive window is enabled.
    pub const fn is_http2_adaptive_window(&self) -> bool {
        self.http2_adaptive_window
    }

    /// Maximum concurrent HTTP/2 streams per connection (`None` uses hyper's
    /// default).
    pub const fn http2_max_concurrent_streams(mut self, max: Option<u32>) -> Self {
        self.http2_max_concurrent_streams = max;
        self
    }

    /// Configured HTTP/2 max concurrent streams, if any.
    pub const fn get_http2_max_concurrent_streams(&self) -> Option<u32> {
        self.http2_max_concurrent_streams
    }

    /// Interval for HTTP/2 PING keep-alive frames (`None` disables pings).
    pub const fn http2_keep_alive_interval(mut self, interval: Option<Duration>) -> Self {
        self.http2_keep_alive_interval = interval;
        self
    }

    /// Configured HTTP/2 keep-alive ping interval, if any.
    pub const fn get_http2_keep_alive_interval(&self) -> Option<Duration> {
        self.http2_keep_alive_interval
    }

    /// Timeout for an HTTP/2 keep-alive PING acknowledgement before closing
    /// the connection.
    pub const fn http2_keep_alive_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.http2_keep_alive_timeout = timeout;
        self
    }

    /// Configured HTTP/2 keep-alive ping timeout, if any.
    pub const fn get_http2_keep_alive_timeout(&self) -> Option<Duration> {
        self.http2_keep_alive_timeout
    }
}

/// Thin per-connection wrapper that converts hyper's [`Incoming`] body to
/// [`Body`] and deposits [`ConnectInfo<SocketAddr>`] on every request —
/// without an async `MakeService` round-trip per accept.
#[derive(Clone)]
struct ConnectInfoService<S> {
    inner: S,
    remote_addr: SocketAddr,
}

impl<S> Service<http::Request<Incoming>> for ConnectInfoService<S>
where
    S: Service<http::Request<Body>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    #[inline]
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    #[inline]
    fn call(&mut self, req: http::Request<Incoming>) -> Self::Future {
        let mut req = req.map(Body::new);
        req.extensions_mut().insert(ConnectInfo(self.remote_addr));
        self.inner.call(req)
    }
}

/// Build the shared hyper HTTP/1 + HTTP/2 auto-builder once per server.
fn build_conn_builder(options: &ServeOptions) -> AutoBuilder<TokioExecutor> {
    let mut builder = AutoBuilder::new(TokioExecutor::new());

    {
        let mut h1 = builder.http1();
        h1.timer(TokioTimer::new())
            .keep_alive(options.http1_keep_alive)
            .pipeline_flush(options.http1_pipeline_flush);
        if let Some(timeout) = options.http1_header_read_timeout {
            h1.header_read_timeout(timeout);
        }
    }

    {
        let mut h2 = builder.http2();
        // CONNECT protocol needed for HTTP/2 WebSockets (RFC 8441).
        h2.timer(TokioTimer::new())
            .enable_connect_protocol()
            .adaptive_window(options.http2_adaptive_window);
        if let Some(max) = options.http2_max_concurrent_streams {
            h2.max_concurrent_streams(max);
        }
        if let Some(interval) = options.http2_keep_alive_interval {
            h2.keep_alive_interval(interval);
        }
        if let Some(timeout) = options.http2_keep_alive_timeout {
            h2.keep_alive_timeout(timeout);
        }
    }

    builder
}

/// Connection-level errors on `accept()` that are safe to ignore immediately
/// without backing off (client reset/abort before accept completed).
fn is_connection_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

/// Serve `routes` on `listener` until `shutdown` resolves, then drain.
///
/// Returns the server future; nothing runs until it is polled. The future
/// resolves `Ok(())` once every connection accepted before `shutdown` fired has
/// finished, or `Err` if accepting failed. `ConnectInfo<SocketAddr>` is
/// installed unconditionally (see the module docs).
///
/// # Example
///
/// ```rust,no_run
/// # async fn demo(routes: r2e_http::Routes) -> std::io::Result<()> {
/// use r2e_http::server::{serve, ServeOptions};
///
/// let listener = r2e_rt::bind_tcp("127.0.0.1:3000").await?;
/// let shutdown = r2e_rt::shutdown_signal();
/// serve(listener, routes, shutdown, ServeOptions::default().tcp_nodelay(true)).await
/// # }
/// ```
pub fn serve<S>(
    listener: r2e_rt::TcpListener,
    routes: Routes,
    shutdown: S,
    options: ServeOptions,
) -> impl Future<Output = io::Result<()>> + Send + 'static
where
    S: Future<Output = ()> + Send + 'static,
{
    async move {
        let router = routes.into_inner();
        let builder = build_conn_builder(&options);
        let graceful = GracefulShutdown::new();
        let mut shutdown = pin!(shutdown);

        loop {
            let accepted = r2e_rt::select! {
                res = listener.accept() => res,
                _ = &mut shutdown => {
                    tracing::trace!("graceful shutdown signal received; stopping accept loop");
                    break;
                }
            };

            let (stream, remote_addr) = match accepted {
                Ok(pair) => pair,
                Err(err) if is_connection_error(&err) => continue,
                Err(err) => {
                    // Process-level accept failure (e.g. EMFILE/ENFILE): back
                    // off briefly rather than spinning at 100% CPU, while
                    // staying responsive to shutdown.
                    tracing::error!(error = %err, "TCP accept error; backing off before retry");
                    r2e_rt::select! {
                        _ = r2e_rt::sleep(Duration::from_secs(1)) => continue,
                        _ = &mut shutdown => break,
                    }
                }
            };

            if options.tcp_nodelay
                && let Err(e) = stream.set_nodelay(true)
            {
                tracing::warn!(error = %e, "failed to set TCP_NODELAY on accepted connection");
            }

            let svc = ConnectInfoService {
                inner: router.clone(),
                remote_addr,
            };
            let hyper_service = TowerToHyperService::new(svc);
            let conn = builder
                .serve_connection_with_upgrades(TokioIo::new(stream), hyper_service)
                .into_owned();
            let watched = graceful.watch(conn);

            r2e_rt::spawn(async move {
                if let Err(err) = watched.await {
                    tracing::trace!(error = %err, "HTTP connection error");
                }
            });
        }

        // Stop listening before draining in-flight connections so the port is
        // released promptly and no further connections queue up.
        drop(listener);
        graceful.shutdown().await;
        Ok(())
    }
}
