//! Panic capture: the report/hook contract shared by every execution surface
//! ([`PanicReport`], [`PanicOrigin`], [`PanicHook`]), plus the HTTP layer that
//! turns a panicking handler into a 500 in the application's error envelope
//! ([`ErrorProjector`]; `{"error":"Internal server error"}` by default)
//! **and** into something an operator can see.
//!
//! The HTTP catch-panic layer lives here; the executor pool (and, through it,
//! `#[scheduled]` ticks) catches its own unwinds in `r2e-executor` and reports
//! them through the same [`report_caught_panic`] seam — one hook, one
//! [`PANIC_TARGET`] line per panic, whatever the origin.
//!
//! # Why R2E owns this instead of tower-http's `catch_panic`
//!
//! tower-http's handler only ever receives the unwind payload, so a response
//! is all it can produce: no log line, no route, no hook. This layer keeps the
//! same response contract and adds the two things a service actually needs
//! when a handler panics — one structured `tracing::error!` and one optional
//! application callback ([`PanicHook`]).
//!
//! # Where it sits, and why that is the whole point
//!
//! [`HttpTraceResponseFuture`](crate::runtime::http_trace::HttpTraceResponseFuture)
//! enters the request span around the *inner* poll only, so an unwind crossing
//! it drops the span guard on the way out. A catch-panic layer installed
//! **outside** `HttpTrace` therefore runs with no request span current — its
//! log line cannot carry `request_id` — and, worse, the unwind has already
//! skipped `HttpTrace`'s response path and the metrics layer: no `request
//! completed` line, no RED series, nothing to alert on.
//!
//! So the primary install slot is **innermost**, below every layer added by
//! [`add_layer`](crate::plugin::PluginBuildContext::add_layer) (tracing and
//! metrics included). A handler panic becomes an ordinary 500 *there*, and
//! that 500 then flows back out through the instrumentation like any other
//! error response. The outermost install stays as a bare last-resort net for
//! panics raised by the outer layers themselves; it never fires for a handler
//! panic, so a panic still produces exactly one error line.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use pin_project_lite::pin_project;
use tower::{Layer, Service};

pub use crate::error::panic::{
    panic_message, report_caught_panic, PanicHook, PanicHookSlot, PanicOrigin, PanicReport,
    PANIC_TARGET, UNKNOWN_PAYLOAD, UNNAMED_JOB_LABEL,
};
use crate::error::{ErrorProjector, Rejection};
use crate::http::extract::MatchedPath;
use crate::http::header::HttpRequest as Request;
use crate::http::response::Response;

/// Report the panic (line + hook) and build the 500 — the HTTP catch's exit.
///
/// The 500 is `Rejection::internal("Internal server error")` projected through
/// the application envelope: with the default [`ErrorProjector`] that is the
/// same `{"error":"Internal server error"}` JSON body the layer has always
/// produced — the client contract is unchanged unless the app installed an
/// envelope of its own.
fn handle_panic(
    payload: Box<dyn Any + Send>,
    route: Option<&MatchedPath>,
    hook: Option<&PanicHook>,
    projector: &ErrorProjector,
) -> Response {
    report_caught_panic(
        payload.as_ref(),
        PanicOrigin::Http {
            route: route.map(MatchedPath::as_str),
        },
        hook,
    );
    projector.project(Rejection::internal("Internal server error"))
}

/// Immutable configuration shared across a [`CatchPanicLayer`], its
/// [`CatchPanic`] service clones, and every in-flight [`CatchPanicFuture`]
/// behind one `Arc` (one refcount bump per request instead of cloning `hook`
/// and `projector` separately).
#[derive(Default)]
struct CatchPanicConfig {
    hook: Option<PanicHook>,
    projector: ErrorProjector,
}

/// [`Layer`] installing [`CatchPanic`].
#[derive(Clone, Default)]
pub struct CatchPanicLayer {
    config: Arc<CatchPanicConfig>,
}

impl CatchPanicLayer {
    /// The layer with no application hook and the default envelope: log line
    /// + `{"error":"Internal server error"}` 500.
    pub fn new() -> Self {
        Self::default()
    }

    /// The layer with an optional application hook invoked once per caught
    /// panic, answering through `projector`'s envelope.
    pub fn with(hook: Option<PanicHook>, projector: ErrorProjector) -> Self {
        Self {
            config: Arc::new(CatchPanicConfig { hook, projector }),
        }
    }
}

impl<S> Layer<S> for CatchPanicLayer {
    type Service = CatchPanic<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CatchPanic {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// Catches an unwind from the inner service — raised synchronously in `call`
/// or later while polling its future — and answers a 500 in the application's
/// error envelope.
#[derive(Clone)]
pub struct CatchPanic<S> {
    inner: S,
    config: Arc<CatchPanicConfig>,
}

impl<S, ReqBody> Service<Request<ReqBody>> for CatchPanic<S>
where
    S: Service<Request<ReqBody>, Response = Response>,
{
    type Response = Response;
    type Error = S::Error;
    type Future = CatchPanicFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        // An `Arc<str>` bump, not a copy: `MatchedPath` is the route template
        // the router already interned. `None` at the outermost install slot,
        // where routing has not happened yet from this layer's point of view.
        let route = req.extensions().get::<MatchedPath>().cloned();

        match std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.call(req))) {
            Ok(future) => CatchPanicFuture {
                inner: Some(future),
                response: None,
                route,
                config: Some(Arc::clone(&self.config)),
            },
            Err(payload) => CatchPanicFuture {
                inner: None,
                response: Some(Box::new(handle_panic(
                    payload,
                    route.as_ref(),
                    self.config.hook.as_ref(),
                    &self.config.projector,
                ))),
                route: None,
                config: None,
            },
        }
    }
}

pin_project! {
    /// Response future of [`CatchPanic`].
    ///
    /// `inner` is `None` once the panic has already been turned into a
    /// response — either by a synchronous unwind out of `call`, or by an
    /// unwind out of an earlier poll.
    pub struct CatchPanicFuture<F> {
        #[pin]
        inner: Option<F>,
        // Boxed so the cold synchronous-unwind response does not inflate every
        // normal request future (this layer is installed at two slots).
        response: Option<Box<Response>>,
        route: Option<MatchedPath>,
        // `None` only on the already-answered path (the response is built).
        config: Option<Arc<CatchPanicConfig>>,
    }
}

impl<F, E> Future for CatchPanicFuture<F>
where
    F: Future<Output = Result<Response, E>>,
{
    type Output = Result<Response, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut this = self.project();

        // The synchronous-unwind path: the 500 was built in `call`.
        if let Some(response) = this.response.take() {
            return Poll::Ready(Ok(*response));
        }

        let Some(inner) = this.inner.as_mut().as_pin_mut() else {
            panic!("CatchPanicFuture polled after completion");
        };

        match std::panic::catch_unwind(AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(poll) => poll,
            Err(payload) => {
                // Drop the panicked future before anything else: it unwound
                // mid-poll, so its state is unknown and it must never be
                // polled again.
                this.inner.set(None);
                let config = this
                    .config
                    .as_ref()
                    .expect("CatchPanicFuture: config present while the inner future is");
                Poll::Ready(Ok(handle_panic(
                    payload,
                    this.route.as_ref(),
                    config.hook.as_ref(),
                    &config.projector,
                )))
            }
        }
    }
}
