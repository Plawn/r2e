//! Cancellation tokens and the injectable [`ShutdownToken`] bean.

use std::future::Future;

/// A cancellation signal shared by a tree of tasks.
///
/// Wraps `tokio_util::sync::CancellationToken` as a **newtype** rather than
/// re-exporting it, because this type is in r2e's public API
/// (`ServeContext::shutdown_token`, `ConfigWatchContext`, `LiveConfigStream::drive`).
/// A downstream app consuming R2E's shutdown API must not have to add
/// `tokio-util` to its own `Cargo.toml`, and a runtime swap must not force
/// every app to change.
///
/// Cancellation is level-triggered and permanent: once [`cancel`](Self::cancel)
/// has been called, [`is_cancelled`](Self::is_cancelled) stays `true` and
/// [`cancelled`](Self::cancelled) resolves immediately, forever. Clones share
/// one signal; [`child_token`](Self::child_token) creates a token that can be
/// cancelled on its own **and** is cancelled with its parent.
#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
#[derive(Clone, Debug, Default)]
pub struct CancelToken(tokio_util::sync::CancellationToken);

impl CancelToken {
    /// Create a fresh, un-cancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a token cancelled by [`cancel`](Self::cancel) on itself **or** on
    /// this (parent) token.
    #[must_use]
    pub fn child_token(&self) -> Self {
        Self(self.0.child_token())
    }

    /// Cancel this token and every child of it. Idempotent.
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// Whether [`cancel`](Self::cancel) has already fired.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Resolves once the token is cancelled — immediately if it already is.
    ///
    /// Cancellation-safe: usable as a [`select!`](crate::select) branch.
    pub async fn cancelled(&self) {
        self.0.cancelled().await;
    }

    /// The owned form of [`cancelled`](Self::cancelled): a `'static` future,
    /// for the callers that must hand cancellation to something outliving the
    /// borrow (axum's `with_graceful_shutdown`, a spawned task).
    pub fn cancelled_owned(self) -> impl Future<Output = ()> + Send + 'static {
        self.0.cancelled_owned()
    }

    /// Convert into a guard that cancels the token when dropped.
    ///
    /// The way to make cancellation survive the *uncontrolled* exits — a panic
    /// unwinding out of the owner, or the whole future being dropped.
    #[must_use]
    pub fn drop_guard(self) -> CancelDropGuard {
        CancelDropGuard(self.0.drop_guard())
    }

    /// The wrapped tokio-util token.
    ///
    /// Migration seam: crates not yet moved onto [`CancelToken`] take a raw
    /// `CancellationToken`, so the flipped r2e-core APIs hand them one through
    /// `.into()` / this accessor. Not part of the stable surface.
    #[doc(hidden)]
    #[must_use]
    #[expect(
        clippy::disallowed_types,
        reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
    )]
    pub fn into_inner(self) -> tokio_util::sync::CancellationToken {
        self.0
    }

    /// Borrow the wrapped tokio-util token. See [`into_inner`](Self::into_inner).
    #[doc(hidden)]
    #[must_use]
    #[expect(
        clippy::disallowed_types,
        reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
    )]
    pub fn inner(&self) -> &tokio_util::sync::CancellationToken {
        &self.0
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
impl From<tokio_util::sync::CancellationToken> for CancelToken {
    fn from(token: tokio_util::sync::CancellationToken) -> Self {
        Self(token)
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "this IS the sanctioned wrapper the workspace-wide deny points to"
)]
impl From<CancelToken> for tokio_util::sync::CancellationToken {
    fn from(token: CancelToken) -> Self {
        token.0
    }
}

/// Guard returned by [`CancelToken::drop_guard`] — cancels the token on drop.
///
/// [`disarm`](Self::disarm) gives the token back without cancelling it.
#[derive(Debug)]
pub struct CancelDropGuard(tokio_util::sync::DropGuard);

impl CancelDropGuard {
    /// Give up the guard without cancelling, returning the token.
    #[must_use]
    pub fn disarm(self) -> CancelToken {
        CancelToken(self.0.disarm())
    }
}

/// The application's shutdown signal, as an **injectable bean**.
///
/// Every `AppBuilder::new()` provides one, so `#[inject] shutdown:
/// ShutdownToken` resolves in any bean, producer or controller without the app
/// declaring anything (it is still a normal bean: a module must list it in
/// `imports(...)` like any other — there are no ambient beans in R2E).
///
/// It wraps a [`CancelToken`] that is a **child of the app shutdown root** —
/// the token `PreparedApp::run()` cancels when the graceful drain starts (after
/// the `on_drain` hooks and the plugin shutdown hooks, at the moment the
/// listener stops accepting and in-flight requests begin draining) and that a
/// drop guard fires on every uncontrolled exit as well (a panic unwinding out
/// of the run loop, an aborted boot, the `run()` future being dropped by an
/// `r2e dev` hot patch). Long-lived work that must not outlive the process —
/// an SSE stream, a poll loop, a worker inside a request — should select on
/// [`cancelled`](Self::cancelled) so the drain can actually complete.
///
/// Being a *child* rather than the root itself means user code can
/// [`child_token`](Self::child_token) and cancel its own scope without shutting
/// the application down; there is deliberately no `cancel()` on the bean.
/// Programmatic shutdown stays `StopHandle::stop()`.
///
/// # Under `r2e dev`
///
/// The token is **cycle-scoped**: each hot-patch cycle builds a fresh graph
/// with a fresh child of that cycle's shutdown root, and the previous cycle's
/// token is cancelled when its `run()` future is dropped. It is therefore
/// excluded from the partial-rebuild pinning that carries `.provide()`-ed
/// values across patches (it would otherwise resurrect an already-cancelled
/// token), and every bean that injects it is force-rebuilt on each patch.
#[derive(Clone, Debug)]
pub struct ShutdownToken(CancelToken);

impl ShutdownToken {
    /// Wrap a cancellation token as the app shutdown bean.
    ///
    /// `AppBuilder::new()` calls this with a child of the app shutdown root;
    /// apps normally *read* the bean rather than mint one. The constructor is
    /// public for **tests**, which override the bean
    /// (`.override_bean(ShutdownToken::from_token(my_token))`) to drive the
    /// drain by hand — the bean itself has no `cancel()`, so holding the
    /// `CancelToken` is the only way to fire it.
    #[must_use]
    pub fn from_token(token: CancelToken) -> Self {
        Self(token)
    }

    /// A standalone, never-cancelled token, detached from any application.
    ///
    /// For unit tests and for the `with_state()` path, where there is no bean
    /// graph to resolve one from.
    #[must_use]
    pub fn detached() -> Self {
        Self(CancelToken::new())
    }

    /// Whether graceful shutdown has begun.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Resolves once shutdown begins — immediately if it already has.
    ///
    /// Cancellation-safe: usable as a [`select!`](crate::select) branch.
    pub async fn cancelled(&self) {
        self.0.cancelled().await;
    }

    /// The owned form of [`cancelled`](Self::cancelled): a `'static` future,
    /// for the callers that must hand the signal to something outliving the
    /// borrow (a spawned task, a stream combinator).
    pub fn cancelled_owned(self) -> impl Future<Output = ()> + Send + 'static {
        self.0.cancelled_owned()
    }

    /// A token cancelled by app shutdown **or** on its own — the way to scope
    /// a sub-tree of work without touching the application's lifecycle.
    #[must_use]
    pub fn child_token(&self) -> CancelToken {
        self.0.child_token()
    }

    /// The underlying [`CancelToken`], for the APIs that take one
    /// (`ManagedResource`, `LiveConfigStream::drive`, a plugin's own helper).
    ///
    /// Cancelling it cancels *this* token and its children, never the
    /// application: it is a child of the app root, not the root.
    #[must_use]
    pub fn token(&self) -> &CancelToken {
        &self.0
    }
}

impl From<ShutdownToken> for CancelToken {
    fn from(token: ShutdownToken) -> Self {
        token.0
    }
}
