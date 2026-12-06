//! Opaque-token backends: RFC 7662 introspection and OIDC `userinfo`.
//! The IdP side is a mini raw-TCP HTTP server (no extra dev-deps) that logs
//! every full raw request (start line, headers and body).

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use r2e_core::rt::io::{AsyncReadExt, AsyncWriteExt};
use r2e_core::rt::{TcpListener, TcpStream};
use r2e_mcp::auth::{
    DiscoveryClient, IntrospectionBackend, McpAuthError, OAuthServerMetadata,
    TokenValidatorBackend, UserinfoBackend,
};
use serde_json::{json, Value};

const ISSUER: &str = "http://idp.test";
const RESOURCE: &str = "http://localhost:3000/mcp";

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One-connection-at-a-time canned endpoint: answers each request with the
/// response `respond(path)` returns, and logs the FULL raw request
/// (content-length-framed, so POST bodies are captured even when they
/// arrive in a separate segment).
pub(crate) async fn mini_endpoint(
    respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    canned_endpoint(respond, None, Duration::ZERO).await
}

/// Long enough that no flight completes while `join!` makes its first pass.
const FLIGHT_DELAY: Duration = Duration::from_millis(50);

/// [`mini_endpoint`] that waits `delay` before each answer, so no validation
/// can complete within its first poll. CI (Linux, multi-thread runtime)
/// showed that against an immediate answer a flight can finish before
/// `join!` polls the next future, which frees its slot in the flight table.
async fn delayed_endpoint(
    respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    delay: Duration,
) -> (String, Arc<Mutex<Vec<String>>>) {
    canned_endpoint(respond, None, delay).await
}

type Responder = dyn Fn(&str) -> (u16, Value) + Send + Sync;

/// `held: None` serves one connection at a time. `Some(tokens)` serves every
/// connection on its own task (a client that connects and never sends its
/// request blocks nothing) and never answers a request for one of `tokens`.
/// Every answer waits `delay` first.
async fn canned_endpoint(
    respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    held: Option<&'static [&'static str]>,
    delay: Duration,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::clone(&log);
    let respond: Arc<Responder> = Arc::new(respond);
    r2e_core::rt::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Some(held) = held else {
                let request = read_request(&mut stream).await;
                answer(stream, request, &*respond, &requests, delay).await;
                continue;
            };
            let (respond, requests) = (Arc::clone(&respond), Arc::clone(&requests));
            r2e_core::rt::spawn(async move {
                let request = read_request(&mut stream).await;
                if held.iter().any(|token| request_is_for(&request, token)) {
                    requests.lock().unwrap().push(request);
                    std::future::pending::<()>().await; // `stream` stays open
                } else {
                    answer(stream, request, &*respond, &requests, delay).await;
                }
            });
        }
    });
    (base, log)
}

/// [`mini_endpoint`] that serves every connection on its own task and never
/// answers a request for one of the `held` tokens (logged, connection kept
/// open): their validations stay in flight for as long as the test needs
/// them, whatever the scheduling. The other requests are answered after
/// `delay` (see [`delayed_endpoint`]).
async fn holding_endpoint(
    respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    held: &'static [&'static str],
    delay: Duration,
) -> (String, Arc<Mutex<Vec<String>>>) {
    canned_endpoint(respond, Some(held), delay).await
}

/// Reads one content-length-framed request off `stream`.
async fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let request = loop {
        let n = match stream.read(&mut tmp).await {
            Ok(0) | Err(_) => break String::from_utf8_lossy(&buf).into_owned(),
            Ok(n) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(header_end) = text.find("\r\n\r\n") {
            let content_length = text
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if buf.len() >= header_end + 4 + content_length {
                break text;
            }
        }
    };
    request
}

/// Logs `request` and writes the canned `respond(path)` answer.
async fn answer(
    mut stream: TcpStream,
    request: String,
    respond: &Responder,
    requests: &Mutex<Vec<String>>,
    delay: Duration,
) {
    if !delay.is_zero() {
        r2e_core::rt::sleep(delay).await;
    }
    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
    requests.lock().unwrap().push(request);
    let (status, body) = respond(&path);
    let body = body.to_string();
    let reason = if status == 200 { "OK" } else { "Error" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Fixed (`discovery: off`-style) metadata carrying only the given opaque
/// endpoints.
fn fixed_discovery(
    introspection: Option<String>,
    userinfo: Option<String>,
) -> Arc<DiscoveryClient> {
    Arc::new(DiscoveryClient::fixed(OAuthServerMetadata::from_endpoints(
        ISSUER,
        None,
        None,
        None,
        userinfo,
        introspection,
    )))
}

fn introspection_backend(endpoint: &str) -> IntrospectionBackend {
    IntrospectionBackend::new(
        reqwest::Client::new(),
        fixed_discovery(None, None),
        "rs-client",
        "rs-secret",
    )
    .with_endpoint(endpoint)
}

fn active_response() -> Value {
    json!({
        "active": true,
        "sub": "alice",
        "scope": "mcp:read mcp:write",
        "aud": RESOURCE,
        "exp": unix_now() + 3600,
        "iss": ISSUER,
        "realm_access": { "roles": ["admin"] },
    })
}

// ── Introspection ──────────────────────────────────────────────────────────

#[tokio::test]
async fn introspection_accepts_an_active_token() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend =
        introspection_backend(&format!("{base}/introspect")).with_audiences([RESOURCE.to_string()]);

    let principal = backend
        .validate("opaque-token-1")
        .await
        .expect("active token should be accepted");
    assert_eq!(principal.user.sub, "alice");
    assert!(principal.has_scope("mcp:read"));
    assert!(principal.has_scope("mcp:write"));
    assert!(principal.user.roles.contains(&"admin".to_string()));

    // RFC 7662 shape: POST, Basic client credentials, form-encoded token.
    let requests = log.lock().unwrap();
    let request = requests[0].to_ascii_lowercase();
    assert!(
        request.starts_with("post /introspect"),
        "request: {request}"
    );
    assert!(
        request.contains("authorization: basic cnmty2xpzw50onjzlxnly3jlda=="),
        "missing Basic credentials: {request}"
    );
    assert!(
        request.contains("token=opaque-token-1"),
        "request: {request}"
    );
    assert!(
        request.contains("token_type_hint=access_token"),
        "request: {request}"
    );
}

#[tokio::test]
async fn introspection_caches_positive_results_per_token() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    backend.validate("token-a").await.unwrap();
    backend.validate("token-a").await.unwrap();
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "second call must hit the cache"
    );

    backend.validate("token-b").await.unwrap();
    assert_eq!(
        log.lock().unwrap().len(),
        2,
        "a different token is a cache miss"
    );
}

#[tokio::test]
async fn introspection_coalesces_concurrent_misses_for_the_same_token() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let (a, b, c, d) = r2e_core::rt::join!(
        backend.validate("shared-token"),
        backend.validate("shared-token"),
        backend.validate("shared-token"),
        backend.validate("shared-token"),
    );
    assert!(a.is_ok() && b.is_ok() && c.is_ok() && d.is_ok());
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "concurrent cache misses must share one introspection request"
    );
}

#[tokio::test]
async fn introspection_rejects_and_negatively_caches_an_inactive_token() {
    let (base, log) = mini_endpoint(|_| (200, json!({ "active": false }))).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    for _ in 0..2 {
        let err = backend.validate("revoked").await.unwrap_err();
        assert!(
            matches!(err, McpAuthError::InvalidToken("token is not active")),
            "got {err:?}"
        );
    }
    assert_eq!(log.lock().unwrap().len(), 1, "the rejection must be cached");
}

#[tokio::test]
async fn introspection_rejects_a_wrong_audience() {
    let (base, _log) = mini_endpoint(|_| {
        let mut body = active_response();
        body["aud"] = json!("https://other-api.example.com");
        (200, body)
    })
    .await;
    let backend =
        introspection_backend(&format!("{base}/introspect")).with_audiences([RESOURCE.to_string()]);

    let err = backend.validate("foreign").await.unwrap_err();
    assert!(
        matches!(
            err,
            McpAuthError::InvalidToken("token audience does not include this resource")
        ),
        "got {err:?}"
    );
}

#[tokio::test]
async fn introspection_rejects_an_expired_token() {
    let (base, _log) = mini_endpoint(|_| {
        let mut body = active_response();
        body["exp"] = json!(unix_now() - 3600);
        (200, body)
    })
    .await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let err = backend.validate("stale").await.unwrap_err();
    assert!(
        matches!(err, McpAuthError::InvalidToken("token expired")),
        "got {err:?}"
    );
}

#[tokio::test]
async fn introspection_rejects_an_issuer_mismatch() {
    let (base, _log) = mini_endpoint(|_| {
        let mut body = active_response();
        body["iss"] = json!("http://evil.test");
        (200, body)
    })
    .await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let err = backend.validate("foreign-iss").await.unwrap_err();
    assert!(
        matches!(err, McpAuthError::InvalidToken("token issuer mismatch")),
        "got {err:?}"
    );
}

#[tokio::test]
async fn introspection_maps_endpoint_failures_to_upstream_and_never_caches_them() {
    let (base, log) = mini_endpoint(|_| (500, json!({}))).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    for _ in 0..2 {
        let err = backend.validate("whatever").await.unwrap_err();
        assert!(matches!(err, McpAuthError::Upstream(_)), "got {err:?}");
    }
    assert_eq!(
        log.lock().unwrap().len(),
        2,
        "an IdP outage must not be cached — the next request retries"
    );
}

#[tokio::test]
async fn concurrent_introspection_outage_is_coalesced_but_not_cached() {
    let (base, log) = mini_endpoint(|_| (503, json!({}))).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let (a, b) = r2e_core::rt::join!(
        backend.validate("same-token"),
        backend.validate("same-token"),
    );
    assert!(matches!(a, Err(McpAuthError::Upstream(_))));
    assert!(matches!(b, Err(McpAuthError::Upstream(_))));
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "current waiters share the outage"
    );

    assert!(matches!(
        backend.validate("same-token").await,
        Err(McpAuthError::Upstream(_))
    ));
    assert_eq!(
        log.lock().unwrap().len(),
        2,
        "a later request retries because upstream failures are not cached"
    );
}

#[tokio::test]
async fn introspection_without_any_endpoint_names_the_config_key() {
    let backend = IntrospectionBackend::new(
        reqwest::Client::new(),
        fixed_discovery(None, None),
        "rs-client",
        "rs-secret",
    );
    let err = backend.validate("t").await.unwrap_err();
    match err {
        McpAuthError::Upstream(msg) => {
            assert!(
                msg.contains("mcp.auth.introspection-endpoint"),
                "got: {msg}"
            )
        }
        other => panic!("expected Upstream, got {other:?}"),
    }
}

#[tokio::test]
async fn introspection_resolves_the_endpoint_from_discovery() {
    // No `with_endpoint`: the backend must use the advertised
    // `introspection_endpoint` (the mini endpoint sees the request path).
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = IntrospectionBackend::new(
        reqwest::Client::new(),
        fixed_discovery(Some(format!("{base}/discovered-introspect")), None),
        "rs-client",
        "rs-secret",
    );
    backend.validate("token").await.unwrap();
    assert!(log.lock().unwrap()[0]
        .to_ascii_lowercase()
        .starts_with("post /discovered-introspect"));
}

#[tokio::test]
async fn positive_cache_is_capped_by_token_exp() {
    // `exp = now`: the token is still valid (leeway), but the cache entry
    // expires immediately — the second call must re-introspect.
    let (base, log) = mini_endpoint(|_| {
        let mut body = active_response();
        body["exp"] = json!(unix_now());
        (200, body)
    })
    .await;
    let backend = introspection_backend(&format!("{base}/introspect"))
        .with_cache(Duration::from_secs(3600), 16);

    backend.validate("edge").await.unwrap();
    backend.validate("edge").await.unwrap();
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cache_entry_cap_evicts_when_full() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"))
        .with_cache(Duration::from_secs(3600), 1);

    backend.validate("token-a").await.unwrap();
    backend.validate("token-b").await.unwrap(); // evicts token-a (cap 1)
    backend.validate("token-a").await.unwrap(); // must re-introspect
    assert_eq!(log.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn cache_cap_evicts_only_the_least_recently_used_entry() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"))
        .with_cache(Duration::from_secs(3600), 2);

    backend.validate("token-a").await.unwrap(); // request 1
    backend.validate("token-b").await.unwrap(); // request 2
    backend.validate("token-a").await.unwrap(); // make A most recently used
    backend.validate("token-c").await.unwrap(); // request 3, evicts B only
    backend.validate("token-a").await.unwrap(); // still cached
    backend.validate("token-b").await.unwrap(); // request 4

    assert_eq!(
        log.lock().unwrap().len(),
        4,
        "reaching the cap must not flush unrelated live entries"
    );
}

/// Pruning a full flight table drops only finished flights: a token still
/// in flight keeps coalescing even when a new token arrives meanwhile.
#[r2e_core::test]
async fn a_full_flight_table_keeps_the_live_flights() {
    let (base, log) = delayed_endpoint(|_| (200, active_response()), FLIGHT_DELAY).await;
    let backend = introspection_backend(&format!("{base}/introspect"))
        .with_cache(Duration::from_secs(3600), 1);

    let (a, b, a_again) = r2e_core::rt::join!(
        backend.validate("token-a"),
        backend.validate("token-b"), // table full: validates on its own
        backend.validate("token-a"), // joins token-a's flight
    );
    assert!(a.is_ok() && b.is_ok() && a_again.is_ok());
    assert_eq!(log.lock().unwrap().len(), 2, "token-a must be introspected once");
}

// ── Userinfo ───────────────────────────────────────────────────────────────

fn userinfo_backend(endpoint: &str) -> UserinfoBackend {
    UserinfoBackend::new(reqwest::Client::new(), fixed_discovery(None, None))
        .with_endpoint(endpoint)
}

#[tokio::test]
async fn userinfo_accepts_a_token_the_endpoint_accepts() {
    let (base, log) = mini_endpoint(|_| {
        (
            200,
            json!({ "sub": "google-user", "email": "a@example.com" }),
        )
    })
    .await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    let principal = backend
        .validate("ya29.opaque")
        .await
        .expect("accepted token");
    assert_eq!(principal.user.sub, "google-user");
    assert_eq!(principal.user.email.as_deref(), Some("a@example.com"));

    let requests = log.lock().unwrap();
    let request = requests[0].to_ascii_lowercase();
    assert!(request.starts_with("get /userinfo"), "request: {request}");
    assert!(
        request.contains("authorization: bearer ya29.opaque"),
        "request: {request}"
    );
}

#[tokio::test]
async fn userinfo_rejects_a_token_the_endpoint_rejects() {
    let (base, log) = mini_endpoint(|_| (401, json!({ "error": "invalid_token" }))).await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    for _ in 0..2 {
        let err = backend.validate("expired").await.unwrap_err();
        assert!(
            matches!(
                err,
                McpAuthError::InvalidToken("token rejected by the userinfo endpoint")
            ),
            "got {err:?}"
        );
    }
    assert_eq!(log.lock().unwrap().len(), 1, "the rejection must be cached");
}

#[tokio::test]
async fn userinfo_caches_positive_results_per_token() {
    let (base, log) = mini_endpoint(|_| (200, json!({ "sub": "google-user" }))).await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    backend.validate("token").await.unwrap();
    backend.validate("token").await.unwrap();
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn userinfo_coalesces_concurrent_misses_for_the_same_token() {
    let (base, log) = mini_endpoint(|_| (200, json!({ "sub": "google-user" }))).await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    let (a, b, c) = r2e_core::rt::join!(
        backend.validate("shared-token"),
        backend.validate("shared-token"),
        backend.validate("shared-token"),
    );
    assert!(a.is_ok() && b.is_ok() && c.is_ok());
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "concurrent cache misses must share one userinfo request"
    );
}

#[tokio::test]
async fn userinfo_rejects_a_response_without_a_subject() {
    let (base, _log) = mini_endpoint(|_| (200, json!({ "email": "no-sub@example.com" }))).await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    let err = backend.validate("odd").await.unwrap_err();
    assert!(
        matches!(
            err,
            McpAuthError::InvalidToken("userinfo response has no subject")
        ),
        "got {err:?}"
    );
}

#[tokio::test]
async fn userinfo_maps_server_errors_to_upstream() {
    let (base, log) = mini_endpoint(|_| (503, json!({}))).await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    for _ in 0..2 {
        let err = backend.validate("t").await.unwrap_err();
        assert!(matches!(err, McpAuthError::Upstream(_)), "got {err:?}");
    }
    assert_eq!(log.lock().unwrap().len(), 2, "outages are never cached");
}

#[tokio::test]
async fn userinfo_without_any_endpoint_names_the_config_key() {
    let backend = UserinfoBackend::new(reqwest::Client::new(), fixed_discovery(None, None));
    let err = backend.validate("t").await.unwrap_err();
    match err {
        McpAuthError::Upstream(msg) => {
            assert!(msg.contains("mcp.auth.userinfo-endpoint"), "got: {msg}")
        }
        other => panic!("expected Upstream, got {other:?}"),
    }
}

// ── Cache hits reuse the identity built on the miss (task #993) ────────────

/// The opaque path is where "one `AuthenticatedUser` per request" turns into
/// "one per *token*": the cache stores the whole principal, so a hit does not
/// merely avoid the IdP round trip — it must also avoid rebuilding the claims
/// tree. `McpPrincipal.user` is an `Arc`, so the hit hands out the very
/// allocation the miss produced.
#[tokio::test]
async fn an_introspection_cache_hit_reuses_the_identity_built_on_the_miss() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let miss = backend.validate("token-a").await.unwrap();
    let hit = backend.validate("token-a").await.unwrap();
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "the second call must hit the cache"
    );
    assert!(
        Arc::ptr_eq(&miss.user, &hit.user),
        "a cache hit rebuilt the AuthenticatedUser instead of sharing the \
         cached one — see docs/claude/hot-path-clone-audit.md",
    );
    assert_eq!(hit.user.sub, "alice");

    // A different token is a different caller: nothing is shared across them.
    let other = backend.validate("token-b").await.unwrap();
    assert!(
        !Arc::ptr_eq(&miss.user, &other.user),
        "two tokens must not share one identity allocation",
    );
}

/// The same, on the `userinfo` backend — the second construction site the
/// principal is built at.
#[tokio::test]
async fn a_userinfo_cache_hit_reuses_the_identity_built_on_the_miss() {
    let (base, log) = mini_endpoint(|_| {
        (
            200,
            json!({ "sub": "google-user", "email": "a@example.com" }),
        )
    })
    .await;
    let backend = userinfo_backend(&format!("{base}/userinfo"));

    let miss = backend.validate("ya29.opaque").await.unwrap();
    let hit = backend.validate("ya29.opaque").await.unwrap();
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "the second call must hit the cache"
    );
    assert!(
        Arc::ptr_eq(&miss.user, &hit.user),
        "a cache hit rebuilt the AuthenticatedUser instead of sharing the \
         cached one — see docs/claude/hot-path-clone-audit.md",
    );
    assert_eq!(hit.user.sub, "google-user");
}

/// Concurrent misses are coalesced into one IdP call — and therefore into one
/// identity: every waiter gets the same allocation, not one copy each.
#[tokio::test]
async fn coalesced_concurrent_misses_all_share_one_identity() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend = introspection_backend(&format!("{base}/introspect"));

    let (a, b, c, d) = r2e_core::rt::join!(
        backend.validate("shared-token"),
        backend.validate("shared-token"),
        backend.validate("shared-token"),
        backend.validate("shared-token"),
    );
    assert_eq!(log.lock().unwrap().len(), 1, "misses must be coalesced");
    let first = a.unwrap();
    for other in [b.unwrap(), c.unwrap(), d.unwrap()] {
        assert!(
            Arc::ptr_eq(&first.user, &other.user),
            "a coalesced waiter got its own copy of the identity",
        );
    }
}

// ── Singleflight table bound ───────────────────────────────────────────────

fn requests_for(log: &Mutex<Vec<String>>, token: &str) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| request_is_for(r, token))
        .count()
}

fn request_is_for(request: &str, token: &str) -> bool {
    request.contains(&format!("token={token}&")) || request.ends_with(&format!("token={token}"))
}

/// A cancelled validation leaves a dead slot in the flight table; at the
/// cap, the next miss prunes it and coalesces as usual instead of losing
/// coalescing to a slot nobody holds.
#[r2e_core::test]
async fn a_cancelled_flight_does_not_block_coalescing_at_the_cap() {
    let (base, log) = mini_endpoint(|_| (200, active_response())).await;
    let backend =
        introspection_backend(&format!("{base}/introspect")).with_cache(Duration::from_secs(60), 1);

    // Polled once (flight registered, request started), then dropped.
    let _ = r2e_core::rt::timeout(Duration::ZERO, backend.validate("tok-a")).await;

    let (b1, b2) = r2e_core::rt::join!(backend.validate("tok-b"), backend.validate("tok-b"));
    assert!(b1.is_ok() && b2.is_ok());
    assert_eq!(requests_for(&log, "tok-b"), 1, "{:?}", log.lock().unwrap());
}

/// With the cap reached by a live flight, another token validates on its
/// own (no coalescing) instead of growing the table; the live flight still
/// coalesces its own waiters.
///
/// The assertion does not depend on which token registers first. CI (Linux)
/// twice produced the mirror image of the expected log: tok-b coalesced and
/// tok-a went out twice. That is the result you get when the flights
/// register in rotated order, although tokio's `join!` polls its first pass
/// in declaration order. So the test checks only the shape: one token
/// coalesced (1 request), the other validated alone (2 requests). Without
/// the hard bound, both tokens coalesce and only 2 requests go out.
///
/// CI also produced `[1, 1]` (run 47397459447): tok-a's flight completed
/// within its first poll and freed the slot before tok-b arrived. The
/// endpoint therefore answers after a delay (see [`delayed_endpoint`]).
#[r2e_core::test]
async fn a_full_flight_table_validates_new_tokens_uncoalesced() {
    let (base, log) = delayed_endpoint(|_| (200, active_response()), FLIGHT_DELAY).await;
    let backend =
        introspection_backend(&format!("{base}/introspect")).with_cache(Duration::from_secs(60), 1);

    let (a1, b1, b2, a2) = r2e_core::rt::join!(
        backend.validate("tok-a"),
        backend.validate("tok-b"),
        backend.validate("tok-b"),
        backend.validate("tok-a"),
    );
    assert!(a1.is_ok() && b1.is_ok() && b2.is_ok() && a2.is_ok());
    let mut counts = [requests_for(&log, "tok-a"), requests_for(&log, "tok-b")];
    counts.sort_unstable();
    let requests = log.lock().unwrap().clone();
    assert_eq!(
        counts,
        [1, 2],
        "one token must coalesce, the other validate alone: {requests:?}"
    );
    assert_eq!(requests.len(), 3, "{requests:?}");
}

/// `exp` is inclusive: a token expiring this very second (zero leeway) is
/// still accepted. The IdP stamps `exp = now`; across a second boundary
/// the token is legitimately expired, so a few attempts are allowed.
#[r2e_core::test]
async fn introspection_accepts_a_token_expiring_this_second() {
    let (base, _log) = mini_endpoint(|_| {
        let mut body = active_response();
        body["exp"] = unix_now().into();
        (200, body)
    })
    .await;
    let backend = introspection_backend(&format!("{base}/introspect")).with_leeway(0);
    let mut accepted = false;
    for i in 0..5 {
        if backend.validate(&format!("edge-{i}")).await.is_ok() {
            accepted = true;
            break;
        }
    }
    assert!(accepted, "a token with exp == now must be accepted");
}

/// Re-inserting a token that is already cached (two uncoalesced validations
/// of the same token, the flight table being full) overwrites its entry: it
/// never evicts another live entry.
///
/// Nothing here depends on the order in which concurrent validations
/// complete: tok-c and tok-e are cached one after the other (tok-c is the
/// LRU entry), and the flight table is filled by tok-f and tok-g, polled once
/// and held: the endpoint never answers them (each connection is served on
/// its own task, so they block nothing). Only the two tok-d validations
/// insert.
///
/// The endpoint must really hold them. With an endpoint that answered them
/// the single poll of tok-f or tok-g came back `Ready` on CI (Linux), twice
/// (runs 47352843999 and 47354291394).
///
/// The tok-d answers are delayed too: answered at once, the first tok-d
/// could complete (and cache tok-d) within the first pass of `join!`, so the
/// second one hit the cache and never reached the endpoint (CI run
/// 47670790278).
///
/// History: `docs/mutants/r2e-mcp-2026-12-01/auth.md` § Follow-up.
#[r2e_core::test]
async fn re_inserting_a_cached_token_evicts_nothing_else() {
    let (base, log) = holding_endpoint(
        |_| (200, active_response()),
        &["tok-f", "tok-g"],
        FLIGHT_DELAY,
    )
    .await;
    let backend =
        introspection_backend(&format!("{base}/introspect")).with_cache(Duration::from_secs(60), 2);
    backend.validate("tok-c").await.unwrap();
    backend.validate("tok-e").await.unwrap();

    let mut f = Box::pin(backend.validate("tok-f"));
    let mut g = Box::pin(backend.validate("tok-g"));
    // Exactly one poll each (registers the flight, starts the request).
    // Not `timeout(Duration::ZERO, ..)`: its timer only fires on the next
    // ~1 ms tick, long enough for a localhost validation to complete.
    std::future::poll_fn(|cx| {
        let outcome = |p: std::task::Poll<Result<_, McpAuthError>>| p.map(|r| r.map(|_| ()));
        let (pf, pg) = (outcome(f.as_mut().poll(cx)), outcome(g.as_mut().poll(cx)));
        assert!(
            pf.is_pending() && pg.is_pending(),
            "tok-f/tok-g must stay in flight: f={pf:?} g={pg:?}"
        );
        std::task::Poll::Ready(())
    })
    .await;

    // The flight table is full: both tok-d validate alone.
    let (d1, d2) = r2e_core::rt::join!(backend.validate("tok-d"), backend.validate("tok-d"));
    assert!(d1.is_ok() && d2.is_ok());
    assert_eq!(requests_for(&log, "tok-d"), 2, "{:?}", log.lock().unwrap());
    drop((f, g));

    // The first tok-d insert evicted tok-c (LRU); the second only overwrote
    // tok-d, so tok-e is still cached.
    backend.validate("tok-e").await.unwrap();
    assert_eq!(requests_for(&log, "tok-e"), 1, "{:?}", log.lock().unwrap());
}
