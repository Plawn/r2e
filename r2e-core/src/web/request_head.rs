//! Borrowed view of the incoming request head.
//!
//! [`RequestHead`] is the shared vocabulary for framework machinery that runs
//! *before* the handler body and needs to look at the request without owning
//! it: guards (through [`GuardContext::head`](crate::GuardContext::head)) and
//! `#[managed]` resources (through
//! [`ManagedContext::request`](crate::ManagedContext::request)).
//!
//! It is a bundle of borrows — `Copy`, allocation-free, and valid only for the
//! duration of the acquire/check call it was handed to. Anything that must
//! outlive the call has to be cloned out of it.

use std::net::{IpAddr, SocketAddr};

use crate::http::{Extensions, HeaderMap, Method, Uri};

// ── PathParam / PathParams / ClientIp / GuardError ───────────────────────────

/// Typed descriptor for a route path parameter.
///
/// `#[routes]` generates values of this type in a local `path` namespace so
/// guard constructors can refer to path params without raw string literals:
///
/// ```ignore
/// #[guard(ProjectGuard::viewer(path::id))]
/// async fn show(&self, Path(id): Path<ProjectId>) { ... }
/// ```
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct PathParam<T = ()> {
    pub name: &'static str,
    _marker: std::marker::PhantomData<fn() -> T>,
}

impl<T> Clone for PathParam<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for PathParam<T> {}

impl<T> PathParam<T> {
    /// Create a typed descriptor for a named route path parameter.
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _marker: std::marker::PhantomData,
        }
    }

    /// Return the route path parameter name.
    pub const fn name(self) -> &'static str {
        self.name
    }
}

impl<T> AsRef<str> for PathParam<T> {
    fn as_ref(&self) -> &str {
        self.name
    }
}

/// Path parameters extracted from the matched route pattern.
///
/// In production, this borrows Axum's `RawPathParams` with zero copy.
/// For testing, construct via [`PathParams::from_pairs`].
#[derive(Clone, Copy)]
pub struct PathParams<'a>(PathParamsInner<'a>);

#[derive(Clone, Copy)]
enum PathParamsInner<'a> {
    Raw(&'a crate::http::extract::RawPathParams),
    Pairs(&'a [(&'a str, &'a str)]),
}

impl<'a> PathParams<'a> {
    /// Create from Axum's `RawPathParams` (zero copy, used by generated code).
    pub fn from_raw(raw: &'a crate::http::extract::RawPathParams) -> Self {
        Self(PathParamsInner::Raw(raw))
    }

    /// Create from a slice of `(key, value)` pairs (for testing).
    pub fn from_pairs(pairs: &'a [(&'a str, &'a str)]) -> Self {
        Self(PathParamsInner::Pairs(pairs))
    }

    /// Empty path params (convenience for contexts without route matching).
    pub const EMPTY: PathParams<'static> = PathParams(PathParamsInner::Pairs(&[]));

    /// Get a path parameter by name.
    ///
    /// Linear scan — optimal for the typical 1-3 path params.
    ///
    /// # Example
    /// ```ignore
    /// // For route `/orgs/{org_id}/documents/{doc_id}`
    /// // and request path `/orgs/acme/documents/123`
    /// ctx.path_params.get("org_id")  // => Some("acme")
    /// ctx.path_params.get("doc_id")  // => Some("123")
    /// ```
    pub fn get(&self, name: &str) -> Option<&str> {
        match &self.0 {
            PathParamsInner::Raw(raw) => raw.iter().find(|(k, _)| *k == name).map(|(_, v)| v),
            PathParamsInner::Pairs(pairs) => {
                pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
            }
        }
    }

    /// Parse a path parameter into a strongly typed value.
    ///
    /// Missing parameters indicate a guard/route mismatch and return a 500
    /// [`GuardError`]. Values that fail to parse return a 400 [`GuardError`].
    ///
    /// # Example
    /// ```ignore
    /// let id: u64 = ctx.path_params.parse("id")?;
    /// ```
    pub fn parse<T>(&self, name: &str) -> Result<T, GuardError>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        let value = self
            .get(name)
            .ok_or_else(|| GuardError::missing_path_param(name))?;
        value
            .parse()
            .map_err(|err| GuardError::invalid_path_param(name, value, err))
    }
}

/// Where a resolved client IP came from.
///
/// Returned by [`RequestHead::client_ip`] / [`GuardContext::client_ip`](crate::GuardContext::client_ip)
/// / [`PreAuthGuardContext::client_ip`](crate::PreAuthGuardContext::client_ip).
/// Both variants carry a parsed [`IpAddr`], so `Display` renders the **canonical**
/// address (no port, IPv6 aliases collapsed) — which is what IP-keyed guards
/// (rate limiting, allowlists) should use as a bucket key.
///
/// **Trust model:** `Forwarded` is *client-controlled input* unless a reverse
/// proxy **overwrites** `X-Forwarded-For` (a proxy that *appends* leaves the
/// leftmost entry forgeable). `Peer` is the transport source address — never
/// forgeable, but it is the proxy's address when the app sits behind one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIp {
    /// Leftmost entry of the `X-Forwarded-For` header, parsed and canonicalized.
    Forwarded(IpAddr),
    /// Transport peer address (from `ConnectInfo`), port dropped.
    Peer(IpAddr),
}

impl ClientIp {
    /// The address, regardless of where it came from.
    pub fn ip(self) -> IpAddr {
        match self {
            ClientIp::Forwarded(addr) | ClientIp::Peer(addr) => addr,
        }
    }
}

impl std::fmt::Display for ClientIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.ip())
    }
}

/// Parse one `X-Forwarded-For` entry into a canonical [`IpAddr`].
///
/// The header is attacker-controlled text: anything that is not a valid address
/// must be treated as **absent** (so callers fall through to the transport peer
/// address) rather than used verbatim as an identity — otherwise a client can
/// mint an unbounded number of rate-limit buckets, and `::1` / `0:0:0:0:0:0:0:1`
/// / `[::1]:8080` would each get their own.
///
/// Accepted forms (whitespace trimmed):
///
/// | Input | Result |
/// |---|---|
/// | `1.2.3.4` | `1.2.3.4` |
/// | `1.2.3.4:5678` | `1.2.3.4` (port dropped) |
/// | `2001:db8::1` | `2001:db8::1` |
/// | `0:0:0:0:0:0:0:1` | `::1` (canonicalized) |
/// | `[::1]` / `[::1]:8080` | `::1` |
/// | `unknown`, `_hidden`, `bob`, `` | `None` |
pub fn parse_forwarded_ip(value: &str) -> Option<IpAddr> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    // Bare address: `1.2.3.4`, `2001:db8::1`, `0:0:0:0:0:0:0:1`.
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Some(ip);
    }
    // With a port: `1.2.3.4:5678`, `[::1]:8080`.
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Some(addr.ip());
    }
    // Bracketed IPv6 without a port: `[::1]`.
    if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
        && let Ok(ip) = inner.parse::<IpAddr>() {
            return Some(ip);
        }
    None
}

/// Leftmost `X-Forwarded-For` entry, if the header is present and non-empty.
///
/// Raw, **unvalidated** text — see [`forwarded_ip`] for the parsed form.
pub(crate) fn forwarded_for(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Leftmost `X-Forwarded-For` entry parsed into a canonical [`IpAddr`].
///
/// Only the leftmost entry is considered (the client, when the proxy overwrites
/// the header). A malformed leftmost entry yields `None` — it is never repaired
/// by scanning further right, since everything to its right was contributed by
/// the same untrusted hop.
pub(crate) fn forwarded_ip(headers: &HeaderMap) -> Option<IpAddr> {
    forwarded_for(headers).and_then(parse_forwarded_ip)
}

/// A convenient error type for guard and request-head implementations.
///
/// Instead of constructing `Response` manually, guards can return
/// `GuardError` and convert it with `.into()`. It also converts into a
/// [`Rejection`](crate::error::Rejection) (kind chosen from the status, status
/// preserved), which is what the projection layer consumes.
///
/// # Example
/// ```ignore
/// use r2e_core::decorators::guards::GuardError;
///
/// async fn check(&self, ctx: &GuardContext<'_, I>) -> Result<(), Rejection> {
///     if ctx.identity.is_none() {
///         return Err(GuardError::new(StatusCode::FORBIDDEN, "access denied").into());
///     }
///     Ok(())
/// }
/// ```
#[derive(Debug)]
pub struct GuardError {
    pub status: crate::http::StatusCode,
    pub message: String,
}

impl GuardError {
    /// Create a new guard error with the given status and message.
    pub fn new(status: crate::http::StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// 401 Unauthorized guard error.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(crate::http::StatusCode::UNAUTHORIZED, message)
    }

    /// 403 Forbidden guard error.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(crate::http::StatusCode::FORBIDDEN, message)
    }

    /// 400 Bad Request guard error.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(crate::http::StatusCode::BAD_REQUEST, message)
    }

    /// 500 Internal Server Error guard error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(crate::http::StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    /// Error for a guard that references a route path parameter that does not exist.
    pub fn missing_path_param(name: &str) -> Self {
        Self::internal(format!(
            "missing path parameter `{name}` while evaluating guard"
        ))
    }

    /// Error for a path parameter that cannot be parsed as the requested type.
    pub fn invalid_path_param(name: &str, value: &str, err: impl std::fmt::Display) -> Self {
        Self::bad_request(format!(
            "invalid path parameter `{name}` value `{value}`: {err}"
        ))
    }
}

impl From<GuardError> for crate::error::Rejection {
    fn from(e: GuardError) -> Self {
        Self::from_status(e.status, e.message)
    }
}

/// Read-only view of the request head available while acquiring a
/// `#[managed]` resource or running a guard.
///
/// Generated handlers build one per request (only when a route actually needs
/// it) from the extracted request parts, so every field is a plain borrow.
///
/// # Example
///
/// ```ignore
/// impl<S: BeanLookup + Send + Sync> ManagedResource<S> for TenantTx {
///     async fn acquire(context: ManagedContext<'_, S>) -> Result<Self, Self::Error> {
///         let head = context.require_request()?;
///         let tenant = head
///             .header("x-tenant-id")
///             .or_else(|| head.path_param("tenant"))
///             .ok_or_else(|| /* 400 */)?;
///         // ...
///     }
/// }
/// ```
#[derive(Clone, Copy)]
pub struct RequestHead<'a> {
    /// The request method.
    pub method: &'a Method,
    /// The request URI (path, query, and — for absolute-form requests — the
    /// authority).
    pub uri: &'a Uri,
    /// The request headers.
    pub headers: &'a HeaderMap,
    /// Request extensions, as populated by layers and extractors that ran
    /// before the handler (`ConnectInfo`, `MatchedPath`, anything a middleware
    /// or identity extractor parked there).
    pub extensions: &'a Extensions,
    /// Path parameters of the matched route pattern.
    pub path_params: PathParams<'a>,
    /// Transport peer address, when the server records connection info
    /// (`serve_auto` and the sharded server do). `None` under `TestApp`'s
    /// in-process dispatch.
    pub peer_addr: Option<SocketAddr>,
}

impl<'a> RequestHead<'a> {
    /// The request path.
    #[must_use]
    pub fn path(&self) -> &'a str {
        self.uri.path()
    }

    /// The request query string, if any.
    #[must_use]
    pub fn query_string(&self) -> Option<&'a str> {
        self.uri.query()
    }

    /// A header value as UTF-8, or `None` when it is absent or not UTF-8.
    ///
    /// Header names are case-insensitive; pass them lowercase.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// A path parameter of the matched route pattern by name.
    #[must_use]
    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.path_params.get(name)
    }

    /// Parse a path parameter into a strongly typed value.
    pub fn parse_path_param<T>(&self, name: &str) -> Result<T, GuardError>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
    {
        self.path_params.parse(name)
    }

    /// Leftmost `X-Forwarded-For` entry, **raw and unvalidated**.
    #[must_use]
    pub fn forwarded_for(&self) -> Option<&'a str> {
        forwarded_for(self.headers)
    }

    /// Leftmost `X-Forwarded-For` entry parsed into a canonical [`std::net::IpAddr`].
    #[must_use]
    pub fn forwarded_ip(&self) -> Option<std::net::IpAddr> {
        forwarded_ip(self.headers)
    }

    /// Transport peer IP (port dropped), if the server recorded it.
    #[must_use]
    pub fn peer_ip(&self) -> Option<std::net::IpAddr> {
        self.peer_addr.map(|addr| addr.ip())
    }

    /// The client IP: leftmost **parseable** `X-Forwarded-For` entry when
    /// present, else the transport peer IP. `None` when neither is available.
    #[must_use]
    pub fn client_ip(&self) -> Option<ClientIp> {
        self.forwarded_ip()
            .map(ClientIp::Forwarded)
            .or_else(|| self.peer_ip().map(ClientIp::Peer))
    }

    /// The request host: the `Host` header when present, falling back to the
    /// URI authority (set for absolute-form request targets and HTTP/2
    /// `:authority`).
    #[must_use]
    pub fn host(&self) -> Option<&'a str> {
        self.header("host")
            .or_else(|| self.uri.authority().map(|authority| authority.as_str()))
    }

    /// A request extension by type — what a middleware or an identity
    /// extractor parked in `parts.extensions`.
    #[must_use]
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&'a T> {
        self.extensions.get::<T>()
    }
}

impl std::fmt::Debug for RequestHead<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestHead")
            .field("method", &self.method)
            .field("uri", &self.uri)
            .field("peer_addr", &self.peer_addr)
            .finish_non_exhaustive()
    }
}
