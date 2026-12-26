//! Shared HTTP request builder backing [`TestRequest`] and
//! [`SessionRequest`](crate::SessionRequest).

use http::header::{HeaderMap, IntoHeaderName, AUTHORIZATION, CONTENT_TYPE, COOKIE};
use http::{Method, Request};
use r2e_core::http::body::Body;
use serde::Serialize;

use crate::response::{execute_request, TestResponse};
use crate::TestApp;

/// The header [`TestRequest::as_tenant`] sets — the default
/// `HeaderTenantResolver` header.
///
/// A plain string on purpose: naming a tenant in a test request costs one header
/// and one claim, so `r2e-test` stays free of any dependency on `r2e-tenant`.
pub const TENANT_HEADER: &str = "x-tenant-id";

/// The JWT claim [`TestRequest::as_tenant_user`] mints the tenant into — the
/// claim a JWT-based resolver reads.
pub const TENANT_CLAIM: &str = "tenant";

/// Common request fields accumulated by [`RequestBuilder`].
pub(crate) struct RequestParts {
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Option<Vec<u8>>,
    pub(crate) queries: Vec<(String, String)>,
    pub(crate) path_params: Vec<(String, String)>,
    pub(crate) multipart: Option<crate::multipart::MultipartForm>,
}

impl RequestParts {
    pub(crate) fn new(method: Method, path: &str) -> Self {
        Self {
            method,
            path: path.to_string(),
            headers: HeaderMap::new(),
            body: None,
            queries: Vec::new(),
            path_params: Vec::new(),
            multipart: None,
        }
    }

    /// Build an HTTP request from these parts.
    pub(crate) fn into_request(mut self) -> Request<Body> {
        // If multipart was used, encode it and set body + Content-Type.
        if let Some(mp) = self.multipart.take() {
            let ct = mp.content_type();
            self.body = Some(mp.encode());
            self.headers.insert(CONTENT_TYPE, ct.parse().unwrap());
        }

        let path = expand_path(&self.path, &self.path_params);
        let uri = build_uri(&path, &self.queries);
        let body = match self.body {
            Some(b) => Body::from(b),
            None => Body::empty(),
        };
        let mut builder = Request::builder().method(self.method).uri(&uri);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        builder.body(body).unwrap()
    }
}

/// Target of a [`RequestBuilder`]: either a [`TestApp`] or a
/// [`TestSession`](crate::TestSession).
#[doc(hidden)]
pub trait RequestTarget {
    fn test_app(&self) -> &TestApp;
}

impl RequestTarget for &TestApp {
    fn test_app(&self) -> &TestApp {
        self
    }
}

/// Unified HTTP request builder for [`TestRequest`] and
/// [`SessionRequest`](crate::SessionRequest).
pub struct RequestBuilder<T> {
    pub(crate) target: T,
    pub(crate) parts: RequestParts,
}

/// Builder for constructing and sending a test HTTP request.
pub type TestRequest<'a> = RequestBuilder<&'a TestApp>;

impl<T> RequestBuilder<T> {
    pub(crate) fn new(target: T, method: Method, path: &str) -> Self {
        Self {
            target,
            parts: RequestParts::new(method, path),
        }
    }

    /// Add a Bearer token authorization header.
    pub fn bearer(mut self, token: &str) -> Self {
        self.parts
            .headers
            .insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        self
    }

    /// Add a custom header.
    pub fn header(mut self, name: impl IntoHeaderName, value: impl AsRef<str>) -> Self {
        self.parts
            .headers
            .insert(name, value.as_ref().parse().unwrap());
        self
    }

    /// Send this request as tenant `tenant`, through the
    /// [`TENANT_HEADER`](crate::TENANT_HEADER) header (`x-tenant-id`) — the
    /// tenancy counterpart of [`bearer`](Self::bearer).
    ///
    /// Pairs with a header-based resolver; for a resolver that reads the
    /// tenant off the identity, use `as_tenant_user`, which sets both.
    pub fn as_tenant(self, tenant: &str) -> Self {
        self.header(crate::TENANT_HEADER, tenant)
    }

    /// Set the request body as JSON. Also sets Content-Type to `application/json`.
    pub fn json(mut self, body: &impl Serialize) -> Self {
        self.parts.body = Some(r2e_core::json::to_vec(body).unwrap());
        self.parts
            .headers
            .insert(CONTENT_TYPE, "application/json".parse().unwrap());
        self
    }

    /// Set a raw request body.
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.parts.body = Some(body.into());
        self
    }

    /// Set the request body as URL-encoded form data.
    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.parts.body = Some(body.into_bytes());
        self.parts.headers.insert(
            CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        self
    }

    /// Add a cookie to the request.
    pub fn cookie(mut self, name: &str, value: &str) -> Self {
        let new_pair = format!("{name}={value}");
        if let Some(existing) = self.parts.headers.get(COOKIE) {
            let existing = existing.to_str().unwrap();
            let combined = format!("{existing}; {new_pair}");
            self.parts.headers.insert(COOKIE, combined.parse().unwrap());
        } else {
            self.parts.headers.insert(COOKIE, new_pair.parse().unwrap());
        }
        self
    }

    /// Fill a `{name}` placeholder of the request path (RestAssured:
    /// `pathParam`).
    ///
    /// ```ignore
    /// app.get("/users/{id}/posts/{slug}")
    ///     .path_param("id", 42)
    ///     .path_param("slug", "hello world") // sent as `hello%20world`
    ///     .send()
    ///     .await;
    /// ```
    ///
    /// The value is percent-encoded as **one** path segment, so a `/` in
    /// it never changes which route matches. A catch-all placeholder
    /// written `{*name}` keeps its `/` separators and encodes each segment.
    ///
    /// # Panics
    ///
    /// On `send`: if the path has no `{name}` placeholder, or if a placeholder
    /// is left unfilled once path parameters are in use.
    pub fn path_param(mut self, name: impl Into<String>, value: impl std::fmt::Display) -> Self {
        self.parts.path_params.push((name.into(), value.to_string()));
        self
    }

    /// Add a query parameter.
    pub fn query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.parts.queries.push((key.into(), value.into()));
        self
    }

    /// Add multiple query parameters.
    pub fn queries(
        mut self,
        params: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        for (k, v) in params {
            self.parts.queries.push((k.into(), v.into()));
        }
        self
    }

    /// Set the Content-Type header explicitly.
    ///
    /// This is set automatically by `json()` and `form()`, but can be used
    /// independently for custom content types (e.g., `text/xml`, `text/plain`).
    pub fn content_type(mut self, ct: &str) -> Self {
        self.parts.headers.insert(CONTENT_TYPE, ct.parse().unwrap());
        self
    }

    /// Add a file part to the request body (multipart/form-data).
    ///
    /// Implicitly switches the request to multipart encoding.
    pub fn file(
        mut self,
        field_name: &str,
        file_name: &str,
        content_type: &str,
        data: impl Into<Vec<u8>>,
    ) -> Self {
        self.parts
            .multipart
            .get_or_insert_with(crate::multipart::MultipartForm::new)
            .add_file(field_name, file_name, content_type, data);
        self
    }

    /// Add a text field to the request body (multipart/form-data).
    ///
    /// Implicitly switches the request to multipart encoding.
    pub fn field(mut self, name: &str, value: &str) -> Self {
        self.parts
            .multipart
            .get_or_insert_with(crate::multipart::MultipartForm::new)
            .add_text(name, value);
        self
    }

    /// Explicitly mark this request as multipart/form-data.
    ///
    /// Called implicitly by `.file()` and `.field()`.
    pub fn multipart(mut self) -> Self {
        self.parts
            .multipart
            .get_or_insert_with(crate::multipart::MultipartForm::new);
        self
    }
}

impl<T: RequestTarget> RequestBuilder<T> {
    /// Authenticate this request as `sub` with `roles`, using the app's
    /// [`TestJwt`](crate::TestJwt) to mint the Bearer token (Quarkus:
    /// `@TestSecurity`).
    ///
    /// # Panics
    ///
    /// Panics if the app has no `TestJwt` (see [`TestApp::test_jwt`]).
    pub fn as_user(self, sub: &str, roles: &[&str]) -> Self {
        let token = self.target.test_app().test_jwt().token(sub, roles);
        self.bearer(&token)
    }

    /// Authenticate as `sub` **and** name the tenant, both ways at once: the
    /// Bearer token carries a [`TENANT_CLAIM`](crate::TENANT_CLAIM) claim and
    /// the request carries the [`TENANT_HEADER`](crate::TENANT_HEADER) header.
    ///
    /// Setting both is deliberate — a test written this way passes whether the
    /// app resolves its tenant from the header or from the identity, so
    /// swapping resolvers does not rewrite the test suite.
    ///
    /// # Panics
    ///
    /// Panics if the app has no `TestJwt` (see [`TestApp::test_jwt`]).
    pub fn as_tenant_user(self, sub: &str, tenant: &str, roles: &[&str]) -> Self {
        let token = self
            .target
            .test_app()
            .test_jwt()
            .token_builder(sub)
            .roles(roles)
            .claim(crate::TENANT_CLAIM, tenant)
            .build();
        self.bearer(&token).as_tenant(tenant)
    }
}

impl<'a> TestRequest<'a> {
    /// Send the request and return the response.
    pub async fn send(self) -> TestResponse {
        let request = self.parts.into_request();
        execute_request(&self.target.router, request).await
    }
}

// ─── URI & path expansion helpers ───

/// Everything but RFC 3986 "unreserved" characters is escaped in a path
/// parameter value.
const PATH_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode_segment(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, PATH_SEGMENT).to_string()
}

/// Fill the `{name}` / `{*name}` placeholders of `template` with `params`.
///
/// A request that declares no path parameter is returned untouched.
pub(crate) fn expand_path(template: &str, params: &[(String, String)]) -> String {
    if params.is_empty() {
        return template.to_string();
    }
    // Placeholders live in the path, never in a query string written inline.
    let (path, query) = match template.find('?') {
        Some(at) => template.split_at(at),
        None => (template, ""),
    };
    let mut expanded = path.to_string();
    for (name, value) in params {
        let single = format!("{{{name}}}");
        let catch_all = format!("{{*{name}}}");
        if expanded.contains(&single) {
            expanded = expanded.replace(&single, &encode_segment(value));
        } else if expanded.contains(&catch_all) {
            let encoded: Vec<String> = value.split('/').map(encode_segment).collect();
            expanded = expanded.replace(&catch_all, &encoded.join("/"));
        } else {
            panic!("path parameter \"{name}\" has no {{{name}}} placeholder in \"{template}\"");
        }
    }
    // Encoded values cannot contain a brace, so one left here is a placeholder.
    if let Some(start) = expanded.find('{') {
        let rest = &expanded[start..];
        let end = rest.find('}').map_or(rest.len(), |e| e + 1);
        panic!(
            "path placeholder {} was not given a value in \"{template}\"",
            &rest[..end]
        );
    }
    expanded.push_str(query);
    expanded
}

/// Build a URI by merging path and additional query params.
pub(crate) fn build_uri(path: &str, queries: &[(String, String)]) -> String {
    if queries.is_empty() {
        return path.to_string();
    }

    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (k, v) in queries {
        serializer.append_pair(k, v);
    }
    let new_query = serializer.finish();

    if path.contains('?') {
        format!("{path}&{new_query}")
    } else {
        format!("{path}?{new_query}")
    }
}
