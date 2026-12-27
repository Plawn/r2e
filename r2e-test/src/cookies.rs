//! `Set-Cookie` header parsing helpers for [`TestResponse`](crate::TestResponse)
//! and [`TestSession`](crate::TestSession).

/// Parse a `Set-Cookie` header value into `(name, value)`.
pub(crate) fn parse_set_cookie(header_value: &str) -> Option<(&str, &str)> {
    let eq_pos = header_value.find('=')?;
    let name = header_value[..eq_pos].trim();
    let rest = &header_value[eq_pos + 1..];
    let value = rest.split(';').next().unwrap_or("");
    Some((name, value))
}

/// SameSite cookie attribute value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

/// Parsed `Set-Cookie` header with all standard attributes.
#[derive(Debug, Clone)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub path: Option<String>,
    pub domain: Option<String>,
    pub max_age: Option<i64>,
    pub expires: Option<String>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
}

/// Parse a full `Set-Cookie` header into a [`SetCookie`] struct.
///
/// Attribute names are matched case-insensitively (RFC 6265) while preserving
/// the original case of `Path`, `Domain`, and `Expires` values.
pub(crate) fn parse_set_cookie_full(header_value: &str) -> Option<SetCookie> {
    let (name, rest) = header_value.split_once('=')?;
    let name = name.trim().to_string();

    let mut segments = rest.split(';');
    let value = segments.next().unwrap_or("").to_string();

    let mut cookie = SetCookie {
        name,
        value,
        path: None,
        domain: None,
        max_age: None,
        expires: None,
        secure: false,
        http_only: false,
        same_site: None,
    };

    for segment in segments {
        let segment = segment.trim();
        if segment.eq_ignore_ascii_case("secure") {
            cookie.secure = true;
        } else if segment.eq_ignore_ascii_case("httponly") {
            cookie.http_only = true;
        } else if let Some((attr, val)) = segment.split_once('=') {
            let attr = attr.trim();
            let val = val.trim();
            if attr.eq_ignore_ascii_case("path") {
                cookie.path = Some(val.to_string());
            } else if attr.eq_ignore_ascii_case("domain") {
                cookie.domain = Some(val.to_string());
            } else if attr.eq_ignore_ascii_case("max-age") {
                cookie.max_age = val.parse().ok();
            } else if attr.eq_ignore_ascii_case("expires") {
                cookie.expires = Some(val.to_string());
            } else if attr.eq_ignore_ascii_case("samesite") {
                cookie.same_site = if val.eq_ignore_ascii_case("strict") {
                    Some(SameSite::Strict)
                } else if val.eq_ignore_ascii_case("lax") {
                    Some(SameSite::Lax)
                } else if val.eq_ignore_ascii_case("none") {
                    Some(SameSite::None)
                } else {
                    None
                };
            }
        }
    }

    Some(cookie)
}
