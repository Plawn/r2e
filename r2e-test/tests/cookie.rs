use bytes::Bytes;
use http::header::{HeaderMap, HeaderValue};
use http::StatusCode;
use r2e_test::{SameSite, TestResponse};

fn cookie_response(set_cookies: &[&str]) -> TestResponse {
    let mut headers = HeaderMap::new();
    for cookie in set_cookies {
        headers.append("set-cookie", HeaderValue::from_str(cookie).unwrap());
    }
    TestResponse::from_parts(StatusCode::OK, headers, Bytes::new())
}

#[test]
fn test_parse_basic_cookie() {
    let resp = cookie_response(&["session=abc123; Path=/; HttpOnly"]);
    let c = resp.set_cookie("session").unwrap();
    assert_eq!(c.name, "session");
    assert_eq!(c.value, "abc123");
    assert_eq!(c.path, Some("/".to_string()));
    assert!(c.http_only);
    assert!(!c.secure);
    assert!(c.same_site.is_none());
}

#[test]
fn test_parse_all_attributes() {
    let resp = cookie_response(&[
        "token=xyz; Path=/api; Domain=example.com; Max-Age=3600; Secure; HttpOnly; SameSite=Strict",
    ]);
    let c = resp.set_cookie("token").unwrap();
    assert_eq!(c.name, "token");
    assert_eq!(c.value, "xyz");
    assert_eq!(c.path, Some("/api".to_string()));
    assert_eq!(c.domain, Some("example.com".to_string()));
    assert_eq!(c.max_age, Some(3600));
    assert!(c.secure);
    assert!(c.http_only);
    assert_eq!(c.same_site, Some(SameSite::Strict));
}

#[test]
fn test_parse_same_site_variants() {
    for (attr, expected) in [
        ("SameSite=Strict", SameSite::Strict),
        ("SameSite=Lax", SameSite::Lax),
        ("SameSite=None", SameSite::None),
    ] {
        let resp = cookie_response(&[&format!("c=v; {attr}")]);
        let c = resp.set_cookie("c").unwrap();
        assert_eq!(c.same_site, Some(expected));
    }
}

#[test]
fn test_parse_max_age() {
    let resp = cookie_response(&["c=v; Max-Age=7200"]);
    let c = resp.set_cookie("c").unwrap();
    assert_eq!(c.max_age, Some(7200));
}

#[test]
fn test_set_cookies_returns_all() {
    let resp = cookie_response(&["a=1; Path=/", "b=2; Secure"]);
    let cookies = resp.set_cookies();
    assert_eq!(cookies.len(), 2);
    assert_eq!(cookies[0].name, "a");
    assert_eq!(cookies[1].name, "b");
}

#[test]
fn test_assert_cookie_secure() {
    let resp = cookie_response(&["token=abc; Secure"]);
    resp.assert_cookie_secure("token");
}

#[test]
fn test_assert_cookie_http_only() {
    let resp = cookie_response(&["session=abc; HttpOnly"]);
    resp.assert_cookie_http_only("session");
}

#[test]
fn test_assert_cookie_same_site() {
    let resp = cookie_response(&["c=v; SameSite=Lax"]);
    resp.assert_cookie_same_site("c", SameSite::Lax);
}

#[test]
fn test_assert_cookie_path() {
    let resp = cookie_response(&["c=v; Path=/api"]);
    resp.assert_cookie_path("c", "/api");
}

#[test]
fn test_missing_cookie_returns_none() {
    let resp = cookie_response(&["a=1"]);
    assert!(resp.set_cookie("nonexistent").is_none());
}

// ─── TestResponse::cookie / cookies (the `name=value` parser) ───

#[test]
fn test_cookie_picks_the_named_cookie_value() {
    let resp = cookie_response(&["a=1; Path=/", "session=abc123; HttpOnly", "b=2"]);
    assert_eq!(resp.cookie("session").as_deref(), Some("abc123"));
    assert_eq!(resp.cookie("a").as_deref(), Some("1"));
    assert_eq!(resp.cookie("b").as_deref(), Some("2"));
    assert_eq!(resp.cookie("missing"), None);
}

#[test]
fn test_cookie_value_without_attributes_and_trimmed_name() {
    let resp = cookie_response(&[" token =xyz"]);
    assert_eq!(resp.cookie("token").as_deref(), Some("xyz"));
}

#[test]
fn test_cookie_empty_value_is_some_empty() {
    let resp = cookie_response(&["cleared=; Max-Age=0"]);
    assert_eq!(resp.cookie("cleared").as_deref(), Some(""));
}

#[test]
fn test_cookie_without_equals_is_skipped() {
    let resp = cookie_response(&["garbage", "c=v"]);
    assert_eq!(resp.cookie("garbage"), None);
    assert_eq!(resp.cookie("c").as_deref(), Some("v"));
}

#[test]
fn test_cookies_returns_raw_headers_in_order() {
    let resp = cookie_response(&["a=1; Path=/", "b=2; Secure"]);
    assert_eq!(resp.cookies(), vec!["a=1; Path=/", "b=2; Secure"]);
    assert!(cookie_response(&[]).cookies().is_empty());
}


#[test]
fn test_parse_cookie_preserves_path_and_domain_case() {
    let resp = cookie_response(&[
        "session=abc; Path=/Admin/Dashboard; Domain=Auth.Example.COM; Expires=Wed, 21 Oct 2030 07:28:00 GMT",
    ]);
    let c = resp.set_cookie("session").unwrap();
    assert_eq!(c.path.as_deref(), Some("/Admin/Dashboard"));
    assert_eq!(c.domain.as_deref(), Some("Auth.Example.COM"));
    assert_eq!(
        c.expires.as_deref(),
        Some("Wed, 21 Oct 2030 07:28:00 GMT")
    );
}
