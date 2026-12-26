use std::net::{IpAddr, SocketAddr};

use crate::http::{Extensions, HeaderMap, Method, Uri};
use crate::web::request_head::RequestHead;

pub use crate::web::request_head::{
    parse_forwarded_ip, ClientIp, GuardError, PathParam, PathParams,
};
pub(crate) use crate::web::request_head::{forwarded_for, forwarded_ip};

/// Trait representing an authenticated identity (user, service account, etc.).
///
/// Implement this trait on your identity type (e.g. `AuthenticatedUser`) to
/// decouple guards from a concrete identity struct.
///
/// For role-based access control, see `RoleBasedIdentity` in `r2e-security`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `Identity`",
    label = "this type cannot be used as an identity",
    note = "implement `Identity` for your type, or use `AuthenticatedUser` from `r2e-security` which implements it"
)]
pub trait Identity: Send + Sync {
    /// Unique subject identifier (e.g. JWT "sub" claim).
    fn sub(&self) -> &str;

    /// Email associated with this identity, if available.
    fn email(&self) -> Option<&str> {
        None
    }

    /// Validated JWT claims, if available.
    ///
    /// Custom (non-standard) claims live in
    /// [`StandardClaims::extra`](crate::StandardClaims::extra) and are read
    /// with [`StandardClaims::get`](crate::StandardClaims::get).
    fn claims(&self) -> Option<&crate::decorators::claims::StandardClaims> {
        None
    }
}

/// Sentinel type representing the absence of an identity.
///
/// Used as the default `IdentityType` in controllers that have no
/// `#[inject(identity)]` field.
pub struct NoIdentity;

impl Identity for NoIdentity {
    fn sub(&self) -> &str {
        ""
    }
}

/// Context available to guards before the handler body runs.
///
/// Generic over the identity type `I` so that guards can access the full
/// identity object (not just sub/roles strings).
pub struct GuardContext<'a, I: Identity> {
    pub method_name: &'static str,
    pub controller_name: &'static str,
    /// The request method.
    pub method: &'a Method,
    pub headers: &'a HeaderMap,
    pub uri: &'a Uri,
    /// Request extensions as populated by the layers and extractors that ran
    /// before the guard.
    pub extensions: &'a Extensions,
    /// Transport peer address, when the server was started with connection
    /// info (`serve_auto` / the sharded server do). `None` under `TestApp`'s
    /// in-process dispatch and for any transport that does not record it.
    pub peer_addr: Option<SocketAddr>,
    pub path_params: PathParams<'a>,
    pub identity: Option<&'a I>,
}

/// `GET` from a `'static` place, so a hand-built [`GuardContext`] (guard unit
/// tests, non-HTTP adapters) can fill its `method` field without a local
/// binding to borrow from.
#[must_use]
pub fn default_method() -> &'static Method {
    static METHOD: Method = Method::GET;
    &METHOD
}

/// Empty [`Extensions`] from a `'static` place, for the same reason as
/// [`default_method`].
#[must_use]
pub fn no_extensions() -> &'static Extensions {
    static EXTENSIONS: std::sync::LazyLock<Extensions> = std::sync::LazyLock::new(Extensions::new);
    &EXTENSIONS
}

impl<'a, I: Identity> GuardContext<'a, I> {
    /// Build the context from a request head — the one constructor every
    /// transport goes through (HTTP routes, MCP members, gRPC methods).
    ///
    /// `method`, `uri`, `headers` and `extensions` borrow `parts`;
    /// `peer_addr` is read from the [`ConnectInfo<SocketAddr>`](crate::http::ConnectInfo)
    /// extension the server deposits when it serves with connection info
    /// (`None` otherwise). A transport without real HTTP request parts hands
    /// in synthesized ones (MCP's hand-built calls use an empty head, gRPC
    /// builds `POST /<service>/<method>` over the call metadata).
    #[must_use]
    pub fn from_parts(
        parts: &'a crate::http::Parts,
        method_name: &'static str,
        controller_name: &'static str,
        identity: Option<&'a I>,
        path_params: PathParams<'a>,
    ) -> Self {
        Self {
            method_name,
            controller_name,
            method: &parts.method,
            headers: &parts.headers,
            uri: &parts.uri,
            extensions: &parts.extensions,
            peer_addr: parts
                .extensions
                .get::<crate::http::ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
            path_params,
            identity,
        }
    }

    /// The request head as the shared [`RequestHead`] view.
    ///
    /// Lets a guard hand the request to machinery that is not guard-specific —
    /// the same resolution a `#[managed]` resource performs from
    /// [`ManagedContext::request`](crate::ManagedContext::request), for
    /// instance — without duplicating field-by-field plumbing.
    #[must_use]
    pub fn head(&self) -> RequestHead<'_> {
        RequestHead {
            method: self.method,
            uri: self.uri,
            headers: self.headers,
            extensions: self.extensions,
            path_params: self.path_params,
            peer_addr: self.peer_addr,
        }
    }

    /// Convenience accessor for the identity subject.
    pub fn identity_sub(&self) -> Option<&str> {
        self.identity.map(|i| i.sub())
    }

    /// The request path.
    pub fn path(&self) -> &str {
        self.head().path()
    }

    /// The request query string, if any.
    pub fn query_string(&self) -> Option<&str> {
        self.head().query_string()
    }

    /// Get a path parameter by name.
    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.path_params.get(name)
    }

    /// Parse a path parameter into a strongly typed value.
    pub fn parse_path_param<T>(&self, name: &str) -> Result<T, GuardError>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        self.head().parse_path_param(name)
    }

    /// Leftmost `X-Forwarded-For` entry, **raw and unvalidated**.
    pub fn forwarded_for(&self) -> Option<&str> {
        self.head().forwarded_for()
    }

    /// Leftmost `X-Forwarded-For` entry parsed into a canonical [`IpAddr`].
    pub fn forwarded_ip(&self) -> Option<IpAddr> {
        self.head().forwarded_ip()
    }

    /// Transport peer IP (port dropped), if the server recorded it.
    pub fn peer_ip(&self) -> Option<IpAddr> {
        self.head().peer_ip()
    }

    /// The client IP: leftmost **parseable** `X-Forwarded-For` entry when
    /// present, else the transport peer IP. `None` when neither is available.
    pub fn client_ip(&self) -> Option<ClientIp> {
        self.head().client_ip()
    }

    /// Convenience accessor for the identity email.
    pub fn identity_email(&self) -> Option<&str> {
        self.identity.and_then(|i| i.email())
    }

    /// Convenience accessor for the identity's validated JWT claims.
    pub fn identity_claims(&self) -> Option<&crate::decorators::claims::StandardClaims> {
        self.identity.and_then(|i| i.claims())
    }
}

/// Handler-level guard. Runs before the handler body.
/// Returns `Ok(())` to proceed, `Err(Rejection)` to short-circuit: the
/// generated route projects the rejection through the route's error envelope.
///
/// Guards are the handler-level counterpart of `Interceptor<R>` (which is method-level).
/// Built-in guards: `RolesGuard` (in `r2e-security`), `RateLimitGuard` (in `r2e-rate-limit`).
/// Users can implement custom guards and apply them with `#[guard(expr)]`.
///
/// Guards are built **once, at controller registration**, from the resolved
/// bean graph (see [`DecoratorSpec`](crate::decorators::decorator::DecoratorSpec)) — a
/// guard that reads beans holds them as fields; there is no state access at
/// request time. Generic over the identity type `I`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `Guard<{I}>`",
    label = "this type cannot be used as a guard",
    note = "implement `Guard<I>` for your type; if it reads beans, hold them as fields and implement `DecoratorSpec` on its config type, otherwise add `impl SelfBuilt for {Self} {{}}`"
)]
pub trait Guard<I: Identity>: Send + Sync {
    fn check(
        &self,
        ctx: &GuardContext<'_, I>,
    ) -> impl std::future::Future<Output = Result<(), crate::error::Rejection>> + Send;
}

/// Context available to pre-authentication guards.
///
/// Unlike [`GuardContext`], this does not carry identity information — it runs
/// before JWT extraction/validation.
pub struct PreAuthGuardContext<'a> {
    pub method_name: &'static str,
    pub controller_name: &'static str,
    pub headers: &'a HeaderMap,
    pub uri: &'a Uri,
    /// Transport peer address, when the server was started with connection
    /// info (`serve_auto` / the sharded server do). `None` under `TestApp`'s
    /// in-process dispatch and for any transport that does not record it.
    pub peer_addr: Option<SocketAddr>,
    pub path_params: PathParams<'a>,
}

impl<'a> PreAuthGuardContext<'a> {
    /// The request path.
    pub fn path(&self) -> &str {
        self.uri.path()
    }

    /// Leftmost `X-Forwarded-For` entry, **raw and unvalidated**.
    ///
    /// Only trustworthy when a reverse proxy **overwrites** the header, and even
    /// then it is arbitrary client text. Use [`forwarded_ip`](Self::forwarded_ip)
    /// (or [`client_ip`](Self::client_ip)) for anything that keys on the value.
    pub fn forwarded_for(&self) -> Option<&str> {
        forwarded_for(self.headers)
    }

    /// Leftmost `X-Forwarded-For` entry parsed into a canonical [`IpAddr`].
    ///
    /// `None` when the header is absent, empty, or does not parse as an address
    /// (see [`parse_forwarded_ip`]).
    pub fn forwarded_ip(&self) -> Option<IpAddr> {
        forwarded_ip(self.headers)
    }

    /// Transport peer IP (port dropped), if the server recorded it.
    pub fn peer_ip(&self) -> Option<IpAddr> {
        self.peer_addr.map(|addr| addr.ip())
    }

    /// The client IP: leftmost **parseable** `X-Forwarded-For` entry when
    /// present, else the transport peer IP. `None` when neither is available.
    ///
    /// A malformed `X-Forwarded-For` never suppresses the peer fallback.
    /// See [`ClientIp`] for the trust model.
    pub fn client_ip(&self) -> Option<ClientIp> {
        self.forwarded_ip()
            .map(ClientIp::Forwarded)
            .or_else(|| self.peer_ip().map(ClientIp::Peer))
    }

    /// The request query string, if any.
    pub fn query_string(&self) -> Option<&str> {
        self.uri.query()
    }

    /// Get a path parameter by name.
    ///
    /// # Example
    /// ```ignore
    /// // For route `/orgs/{org_id}/documents/{doc_id}`
    /// // and request path `/orgs/acme/documents/123`
    /// ctx.path_param("org_id")  // => Some("acme")
    /// ctx.path_param("doc_id")  // => Some("123")
    /// ```
    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.path_params.get(name)
    }

    /// Parse a path parameter into a strongly typed value.
    ///
    /// Missing parameters indicate a guard/route mismatch and return a 500
    /// [`GuardError`]. Values that fail to parse return a 400 [`GuardError`].
    pub fn parse_path_param<T>(&self, name: &str) -> Result<T, GuardError>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        self.path_params.parse(name)
    }
}

/// Guard that runs **before** authentication (JWT extraction).
///
/// Use this for checks that don't need identity (e.g., global or IP-based rate limiting).
/// This avoids wasting effort on JWT validation when the request will be rejected anyway.
///
/// Like [`Guard`], pre-auth guards are built once at registration from the
/// resolved bean graph — bean deps are fields, not state lookups.
///
/// Apply via `#[pre_guard(MyPreGuard)]` or automatically for `#[rate_limited]` with
/// `key = "global"` or `key = "ip"`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `PreAuthGuard`",
    label = "this type cannot be used as a pre-auth guard",
    note = "implement `PreAuthGuard` for your type and apply it with `#[pre_guard(YourGuard)]`"
)]
pub trait PreAuthGuard: Send + Sync {
    fn check(
        &self,
        ctx: &PreAuthGuardContext<'_>,
    ) -> impl std::future::Future<Output = Result<(), crate::error::Rejection>> + Send;
}
