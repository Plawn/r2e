//! [`TestResponse`] and in-process request execution via `tower::ServiceExt`.

use std::sync::OnceLock;

use bytes::Bytes;
use http::header::{HeaderMap, HeaderName, SET_COOKIE};
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use r2e_core::http::body::Body;
use r2e_core::http::Routes;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tower::util::ServiceExt;

use crate::cookies::{parse_set_cookie, parse_set_cookie_full, SameSite, SetCookie};
use crate::json_path::{json_contains, json_shape_errors, resolve_path};

/// Execute an HTTP request against a router and return a [`TestResponse`].
///
/// This is used by both [`TestRequest::send()`](crate::TestRequest::send) and
/// [`SessionRequest::send()`](crate::SessionRequest::send).
pub(crate) async fn execute_request(router: &Routes, request: Request<Body>) -> TestResponse {
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("failed to send request");

    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("failed to read response body")
        .to_bytes();

    TestResponse {
        status,
        headers,
        body,
        json_cache: OnceLock::new(),
    }
}

/// Response wrapper with status assertions, JSON-path assertions, and body helpers.
pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    json_cache: OnceLock<Value>,
}

impl TestResponse {
    /// Create a `TestResponse` from individual parts.
    ///
    /// Useful for unit-testing response helpers without a running server.
    pub fn from_parts(status: StatusCode, headers: HeaderMap, body: impl Into<Bytes>) -> Self {
        Self {
            status,
            headers,
            body: body.into(),
            json_cache: OnceLock::new(),
        }
    }

    /// Get the cached JSON `Value`, parsing on first access.
    fn json_value(&self) -> &Value {
        self.json_cache.get_or_init(|| {
            r2e_core::json::from_slice(&self.body)
                .unwrap_or_else(|e| panic!("Failed to parse JSON: {e}\nBody: {}", self.text()))
        })
    }

    // ── Status assertions (common codes) ──

    /// Assert status is 200 OK.
    pub fn assert_ok(&self) -> &Self {
        self.assert_status(StatusCode::OK)
    }

    /// Assert status is 201 Created.
    pub fn assert_created(&self) -> &Self {
        self.assert_status(StatusCode::CREATED)
    }

    /// Assert status is 204 No Content.
    pub fn assert_no_content(&self) -> &Self {
        self.assert_status(StatusCode::NO_CONTENT)
    }

    /// Assert status is 400 Bad Request.
    pub fn assert_bad_request(&self) -> &Self {
        self.assert_status(StatusCode::BAD_REQUEST)
    }

    /// Assert status is 401 Unauthorized.
    pub fn assert_unauthorized(&self) -> &Self {
        self.assert_status(StatusCode::UNAUTHORIZED)
    }

    /// Assert status is 403 Forbidden.
    pub fn assert_forbidden(&self) -> &Self {
        self.assert_status(StatusCode::FORBIDDEN)
    }

    /// Assert status is 404 Not Found.
    pub fn assert_not_found(&self) -> &Self {
        self.assert_status(StatusCode::NOT_FOUND)
    }

    /// Assert status is 409 Conflict.
    pub fn assert_conflict(&self) -> &Self {
        self.assert_status(StatusCode::CONFLICT)
    }

    /// Assert status is 422 Unprocessable Entity.
    pub fn assert_unprocessable(&self) -> &Self {
        self.assert_status(StatusCode::UNPROCESSABLE_ENTITY)
    }

    /// Assert status is 429 Too Many Requests.
    pub fn assert_too_many_requests(&self) -> &Self {
        self.assert_status(StatusCode::TOO_MANY_REQUESTS)
    }

    /// Assert status is 500 Internal Server Error.
    pub fn assert_internal_server_error(&self) -> &Self {
        self.assert_status(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// Assert the response has a specific status code.
    pub fn assert_status(&self, expected: StatusCode) -> &Self {
        assert_eq!(
            self.status,
            expected,
            "Expected {expected}, got {}\nBody: {}",
            self.status,
            self.text()
        );
        self
    }

    // ── JSON-path assertions ──

    /// Assert that a JSON path resolves to the expected value.
    ///
    /// Supports dot-separated fields, array indices, projection over arrays,
    /// and `len()`/`size()` (RestAssured: `body("users[0].name", equalTo(..))`):
    /// ```ignore
    /// resp.assert_json_path("users[0].name", "Alice")
    ///     .assert_json_path("users.name", json!(["Alice", "Bob"]))
    ///     .assert_json_path("users.len()", 2)
    ///     .assert_json_path("meta.page", 1)
    ///     .assert_json_path("active", true);
    /// ```
    pub fn assert_json_path(&self, path: &str, expected: impl Into<Value>) -> &Self {
        let root = self.json_value();
        let actual = resolve_path(root, path);
        let expected = expected.into();
        assert_eq!(
            actual, expected,
            "JSON path \"{path}\" assertion failed\n  Expected: {expected}\n  Actual:   {actual}\n  Body: {root}",
        );
        self
    }

    /// Assert that a JSON path satisfies a predicate.
    ///
    /// ```ignore
    /// resp.assert_json_path_fn("tags", |v| v.as_array().unwrap().contains(&json!("rust")));
    /// ```
    pub fn assert_json_path_fn(&self, path: &str, predicate: impl FnOnce(&Value) -> bool) -> &Self {
        let root = self.json_value();
        let actual = resolve_path(root, path);
        assert!(
            predicate(&actual),
            "JSON path \"{path}\" predicate failed\n  Value: {actual}\n  Body: {root}",
        );
        self
    }

    /// Assert that the response JSON contains all keys/values from `expected`.
    pub fn assert_json_contains(&self, expected: Value) -> &Self {
        let root = self.json_value();
        assert!(
            json_contains(root, &expected),
            "JSON contains assertion failed\n  Expected (subset): {expected}\n  Actual: {root}",
        );
        self
    }

    /// Assert that a JSON path value contains the given item (partial match).
    pub fn assert_json_path_contains(&self, path: &str, item: impl Into<Value>) -> &Self {
        let root = self.json_value();
        let actual = resolve_path(root, path);
        let item = item.into();
        assert!(
            json_contains(&actual, &item),
            "JSON path \"{path}\" contains assertion failed\n  Expected (subset): {item}\n  Actual: {actual}\n  Body: {root}",
        );
        self
    }

    /// Assert that the response JSON matches the expected shape (type structure).
    ///
    /// Schema values serve as type exemplars: `0` means "number", `""` means "string",
    /// `true` means "boolean", `[]` checks array element types, `{}` checks nested keys.
    ///
    /// ```ignore
    /// resp.assert_json_shape(json!({
    ///     "id": 0,
    ///     "name": "",
    ///     "active": true,
    ///     "tags": [""]
    /// }));
    /// ```
    pub fn assert_json_shape(&self, schema: Value) -> &Self {
        let root = self.json_value();
        let errors = json_shape_errors(root, &schema, "");
        assert!(
            errors.is_empty(),
            "JSON shape assertion failed:\n{}\n  Body: {root}",
            errors.join("\n"),
        );
        self
    }

    // ── Header assertions ──

    /// Assert that a response header has the expected value.
    pub fn assert_header(&self, name: impl AsRef<str>, expected: &str) -> &Self {
        let name_str = name.as_ref();
        let actual = self.header(name_str);
        assert_eq!(
            actual,
            Some(expected),
            "Header \"{name_str}\" assertion failed\n  Expected: {expected}\n  Actual: {actual:?}",
        );
        self
    }

    /// Assert that a response header exists (regardless of value).
    pub fn assert_header_exists(&self, name: impl AsRef<str>) -> &Self {
        let name_str = name.as_ref();
        assert!(
            self.header(name_str).is_some(),
            "Expected header \"{name_str}\" to exist, but it was not present",
        );
        self
    }

    /// Extract and deserialize a value at a JSON path.
    ///
    /// ```ignore
    /// let name: String = resp.json_path("users[0].name");
    /// let count: usize = resp.json_path("items.len()");
    /// ```
    pub fn json_path<T: DeserializeOwned>(&self, path: &str) -> T {
        let root = self.json_value();
        let value = resolve_path(root, path);
        serde_json::from_value(value.clone()).unwrap_or_else(|e| {
            panic!(
                "Failed to deserialize JSON path \"{path}\": {e}\n  Value: {value}\n  Body: {root}"
            )
        })
    }

    // ── Header access ──

    /// Get a response header value by name.
    pub fn header(&self, name: impl AsRef<str>) -> Option<&str> {
        let name: HeaderName = name.as_ref().parse().ok()?;
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    // ── Cookie access ──

    /// Get a cookie value from the `Set-Cookie` response headers by name.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|cookie_str| {
                let (n, v) = parse_set_cookie(cookie_str)?;
                if n == name {
                    Some(v.to_string())
                } else {
                    None
                }
            })
    }

    /// Return all `Set-Cookie` header values as raw strings.
    pub fn cookies(&self) -> Vec<&str> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect()
    }

    // ── Body helpers ──

    /// Deserialize the entire response body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> T {
        r2e_core::json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("Failed to parse JSON: {e}\nBody: {}", self.text()))
    }

    /// Return the response body as a UTF-8 string.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    /// Return the raw response body bytes.
    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// Return the Content-Type header value, if present.
    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    /// Check whether the response Content-Type indicates JSON.
    pub fn is_json(&self) -> bool {
        self.content_type()
            .map(|ct| ct.starts_with("application/json"))
            .unwrap_or(false)
    }

    /// Deserialize the response body as JSON, returning `None` if parsing fails.
    pub fn json_optional<T: DeserializeOwned>(&self) -> Option<T> {
        r2e_core::json::from_slice(&self.body).ok()
    }

    /// Assert the Content-Type header matches the expected value.
    pub fn assert_content_type(&self, expected: &str) -> &Self {
        let actual = self.content_type().unwrap_or("<missing>");
        assert!(
            actual.starts_with(expected),
            "Content-Type assertion failed\n  Expected: {expected}\n  Actual: {actual}",
        );
        self
    }

    // ── SSE helpers ──

    /// Parse the response body as SSE events.
    pub fn sse_events(&self) -> Vec<crate::sse::ParsedSseEvent> {
        crate::sse::parse_sse_body(&self.text())
    }

    /// Assert that the SSE response contains a typed event with the given data.
    pub fn assert_sse_event(&self, event_type: &str, expected_data: &str) -> &Self {
        let events = self.sse_events();
        let found = events
            .iter()
            .any(|e| e.event.as_deref() == Some(event_type) && e.data == expected_data);
        assert!(
            found,
            "SSE event assertion failed: no event with type=\"{event_type}\" and data=\"{expected_data}\"\n  Events: {events:?}",
        );
        self
    }

    /// Assert that the SSE response contains a data-only event with the given payload.
    pub fn assert_sse_data(&self, expected_data: &str) -> &Self {
        let events = self.sse_events();
        let found = events
            .iter()
            .any(|e| e.event.is_none() && e.data == expected_data);
        assert!(
            found,
            "SSE data assertion failed: no data-only event with data=\"{expected_data}\"\n  Events: {events:?}",
        );
        self
    }

    // ── Cookie attribute helpers ──

    /// Get a fully parsed `SetCookie` from the `Set-Cookie` headers by name.
    pub fn set_cookie(&self, name: &str) -> Option<SetCookie> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|cookie_str| {
                let c = parse_set_cookie_full(cookie_str)?;
                if c.name == name {
                    Some(c)
                } else {
                    None
                }
            })
    }

    /// Return all `Set-Cookie` headers as parsed `SetCookie` structs.
    pub fn set_cookies(&self) -> Vec<SetCookie> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(parse_set_cookie_full)
            .collect()
    }

    /// Assert that a Set-Cookie is marked `Secure`.
    pub fn assert_cookie_secure(&self, name: &str) -> &Self {
        let c = self
            .set_cookie(name)
            .unwrap_or_else(|| panic!("No Set-Cookie header with name \"{name}\""));
        assert!(c.secure, "Expected cookie \"{name}\" to be Secure");
        self
    }

    /// Assert that a Set-Cookie is marked `HttpOnly`.
    pub fn assert_cookie_http_only(&self, name: &str) -> &Self {
        let c = self
            .set_cookie(name)
            .unwrap_or_else(|| panic!("No Set-Cookie header with name \"{name}\""));
        assert!(c.http_only, "Expected cookie \"{name}\" to be HttpOnly");
        self
    }

    /// Assert that a Set-Cookie has a specific `SameSite` value.
    pub fn assert_cookie_same_site(&self, name: &str, expected: SameSite) -> &Self {
        let c = self
            .set_cookie(name)
            .unwrap_or_else(|| panic!("No Set-Cookie header with name \"{name}\""));
        assert_eq!(
            c.same_site,
            Some(expected),
            "Cookie \"{name}\" SameSite assertion failed\n  Expected: {expected:?}\n  Actual: {:?}",
            c.same_site,
        );
        self
    }

    /// Assert that a Set-Cookie has a specific `Path`.
    pub fn assert_cookie_path(&self, name: &str, expected: &str) -> &Self {
        let c = self
            .set_cookie(name)
            .unwrap_or_else(|| panic!("No Set-Cookie header with name \"{name}\""));
        assert_eq!(
            c.path.as_deref(),
            Some(expected),
            "Cookie \"{name}\" Path assertion failed\n  Expected: {expected}\n  Actual: {:?}",
            c.path,
        );
        self
    }
}
