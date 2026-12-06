use r2e_core::http::body::to_bytes;
use r2e_core::http::{Body, HeaderMap, Request, Routes, StatusCode};
use r2e_static::{rust_embed, EmbeddedFrontend};
use tower::ServiceExt;

#[derive(rust_embed::Embed, Clone)]
#[folder = "tests/fixtures"]
struct TestAssets;

async fn get(app: Routes, path: &str) -> (StatusCode, HeaderMap, String) {
    get_with_headers(app, path, &[]).await
}

async fn get_with_headers(
    app: Routes,
    path: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder().uri(path);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    let req = builder.body(Body::empty()).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

async fn make_app(frontend: EmbeddedFrontend) -> Routes {
    r2e_core::AppBuilder::new()
        .plugin(frontend)
        .build_state()
        .await
        .build()
}

// ── Layer stack ────────────────────────────────────────────────────────────

/// The SPA fallback is mounted in the Routes stage, INSIDE the layer stack:
/// a layer installed before the plugin (here `HttpTrace`, which echoes
/// `x-request-id`) wraps static responses too. Mounted from an `add_layer`
/// closure, as it used to be, the fallback sat above every earlier layer and
/// static responses were neither traced nor counted.
#[r2e_core::test]
async fn spa_fallback_is_served_inside_the_layer_stack() {
    let app = r2e_core::AppBuilder::new()
        .plugin(r2e_core::HttpTrace::new())
        .plugin(EmbeddedFrontend::new::<TestAssets>())
        .build_state()
        .await
        .build();

    let (status, headers, body) = get(app, "/some/spa/route").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"));
    assert!(
        headers.contains_key("x-request-id"),
        "HttpTrace installed before the plugin must wrap the fallback"
    );
}

// ── Existing behavior ──────────────────────────────────────────────────────

#[r2e_core::test]
async fn exact_file_match_returns_content_and_mime() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (status, headers, body) = get(app, "/style.css").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("body { margin: 0; }"));
    assert_eq!(headers.get("content-type").unwrap(), "text/css");
}

#[r2e_core::test]
async fn root_serves_index_html() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (status, _, body) = get(app, "/").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"));
}

#[r2e_core::test]
async fn excluded_prefix_returns_404() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (status, _, _) = get(app, "/api/users").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[r2e_core::test]
async fn spa_fallback_returns_index_html() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (status, _, body) = get(app, "/some/unknown/route").await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"));
}

#[r2e_core::test]
async fn spa_disabled_returns_404_for_unknown() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .spa_fallback(false)
            .build(),
    )
    .await;
    let (status, _, _) = get(app, "/some/unknown/route").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[r2e_core::test]
async fn immutable_prefix_sets_cache_control() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (status, headers, _) = get(app, "/assets/app.abc123.js").await;

    assert_eq!(status, StatusCode::OK);
    let cc = headers.get("cache-control").unwrap().to_str().unwrap();
    assert!(cc.contains("immutable"));
    assert!(cc.contains("max-age=31536000"));
}

#[r2e_core::test]
async fn non_immutable_file_gets_default_cache_control() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (_, headers, _) = get(app, "/style.css").await;

    let cc = headers.get("cache-control").unwrap().to_str().unwrap();
    assert!(cc.contains("max-age=3600"));
    assert!(!cc.contains("immutable"));
}

#[r2e_core::test]
async fn etag_header_present() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (_, headers, _) = get(app, "/style.css").await;

    let etag = headers.get("etag").unwrap().to_str().unwrap();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
}

/// The ETag is the lowercase hex SHA-256 of the file, quoted.
#[r2e_core::test]
async fn etag_is_the_hex_sha256_of_the_file() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (_, headers, _) = get(app, "/style.css").await;

    let hash = TestAssets::get("style.css").unwrap().metadata.sha256_hash();
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex.len(), 64);
    assert_eq!(
        headers.get("etag").unwrap().to_str().unwrap(),
        format!("\"{hex}\"")
    );
}

#[r2e_core::test]
async fn base_path_routing() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .base_path("/docs")
            .spa_fallback(false)
            .build(),
    )
    .await;

    let (status, _, body) = get(app.clone(), "/docs/style.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("body { margin: 0; }"));

    let (status, _, body) = get(app.clone(), "/docs/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"));

    let (status, _, _) = get(app, "/other/style.css").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A base path is normalized: trailing slashes are dropped, and `"/"` mounts at
/// the root. `"/"` used to be kept as-is, so every path but `/` lost its
/// leading slash to the prefix strip and answered 404.
#[r2e_core::test]
async fn base_path_is_normalized() {
    for base in ["/docs/", "docs", "/docs//"] {
        let app = make_app(
            EmbeddedFrontend::builder::<TestAssets>()
                .base_path(base)
                .spa_fallback(false)
                .build(),
        )
        .await;
        let (status, _, body) = get(app, "/docs/style.css").await;
        assert_eq!(status, StatusCode::OK, "base path {base:?}");
        assert!(body.contains("body { margin: 0; }"), "base path {base:?}");
    }

    for base in ["/", ""] {
        let app = make_app(
            EmbeddedFrontend::builder::<TestAssets>()
                .base_path(base)
                .spa_fallback(false)
                .build(),
        )
        .await;
        let (status, _, body) = get(app.clone(), "/style.css").await;
        assert_eq!(status, StatusCode::OK, "base path {base:?}");
        assert!(body.contains("body { margin: 0; }"), "base path {base:?}");
        let (status, _, body) = get(app, "/").await;
        assert_eq!(status, StatusCode::OK, "base path {base:?}");
        assert!(body.contains("<h1>Hello</h1>"), "base path {base:?}");
    }
}

/// The base path only matches on a segment boundary: `/docsx/...` is not
/// under `/docs`, and is refused before the SPA fallback could answer it.
#[r2e_core::test]
async fn base_path_matches_whole_segments_only() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .base_path("/docs")
            .build(),
    )
    .await;

    let (status, _, body) = get(app.clone(), "/docs/unknown").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"), "SPA fallback under the base");

    let (status, _, _) = get(app.clone(), "/docsx/style.css").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = get(app, "/docsx").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `into_routes` serves the same files when nested under a sub-path.
#[r2e_core::test]
async fn into_routes_serves_files_when_nested() {
    let frontend = EmbeddedFrontend::builder::<TestAssets>()
        .spa_fallback(false)
        .build();
    let app = Routes::new().nest("/ui", frontend.into_routes());

    let (status, headers, body) = get(app.clone(), "/ui/style.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("body { margin: 0; }"));
    assert!(headers.get("etag").is_some());

    let (status, _, _) = get(app, "/ui/missing.css").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[r2e_core::test]
async fn custom_excluded_prefix() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .exclude_prefix("graphql/")
            .build(),
    )
    .await;

    let (status, _, _) = get(app.clone(), "/api/test").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = get(app, "/graphql/query").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[r2e_core::test]
async fn js_file_has_correct_mime() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (_, headers, _) = get(app, "/assets/app.abc123.js").await;

    let ct = headers.get("content-type").unwrap().to_str().unwrap();
    assert!(ct.contains("javascript"));
}

// ── #1: 304 Not Modified ───────────────────────────────────────────────────

#[r2e_core::test]
async fn if_none_match_returns_304_on_matching_etag() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    // First request to get the ETag.
    let (_, headers, _) = get(app.clone(), "/style.css").await;
    let etag = headers.get("etag").unwrap().to_str().unwrap();

    // Second request with If-None-Match.
    let (status, resp_headers, body) =
        get_with_headers(app, "/style.css", &[("If-None-Match", etag)]).await;

    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(resp_headers.get("etag").unwrap().to_str().unwrap(), etag,);
}

#[r2e_core::test]
async fn if_none_match_returns_200_on_mismatched_etag() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (status, _, body) =
        get_with_headers(app, "/style.css", &[("If-None-Match", "\"wrong-etag\"")]).await;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("body { margin: 0; }"));
}

#[r2e_core::test]
async fn if_none_match_star_returns_304() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (status, _, body) = get_with_headers(app, "/style.css", &[("If-None-Match", "*")]).await;

    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
}

#[r2e_core::test]
async fn if_none_match_multiple_etags() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) = get(app.clone(), "/style.css").await;
    let etag = headers.get("etag").unwrap().to_str().unwrap();

    let multi = format!("\"other\", {}", etag);
    let (status, _, _) = get_with_headers(app, "/style.css", &[("If-None-Match", &multi)]).await;

    assert_eq!(status, StatusCode::NOT_MODIFIED);
}

// ── #2: Compression ────────────────────────────────────────────────────────

#[r2e_core::test]
async fn brotli_served_when_accepted() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (status, headers, _) =
        get_with_headers(app, "/style.css", &[("Accept-Encoding", "br, gzip")]).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-encoding").unwrap().to_str().unwrap(),
        "br",
    );
    assert_eq!(
        headers.get("content-type").unwrap().to_str().unwrap(),
        "text/css",
    );
    assert_eq!(
        headers.get("vary").unwrap().to_str().unwrap(),
        "Accept-Encoding",
    );
}

#[r2e_core::test]
async fn gzip_served_when_br_not_accepted() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (status, headers, _) =
        get_with_headers(app, "/style.css", &[("Accept-Encoding", "gzip")]).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-encoding").unwrap().to_str().unwrap(),
        "gzip",
    );
}

#[r2e_core::test]
async fn uncompressed_when_no_compressed_variant_exists() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    // index.html has no .br/.gz variant
    let (status, headers, body) =
        get_with_headers(app, "/index.html", &[("Accept-Encoding", "br, gzip")]).await;

    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-encoding").is_none());
    assert!(body.contains("<h1>Hello</h1>"));
}

#[r2e_core::test]
async fn compression_disabled_serves_uncompressed() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    let (status, headers, body) =
        get_with_headers(app, "/style.css", &[("Accept-Encoding", "br, gzip")]).await;

    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("content-encoding").is_none());
    assert!(body.contains("body { margin: 0; }"));
}

#[r2e_core::test]
async fn quality_zero_encoding_rejected() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) =
        get_with_headers(app, "/style.css", &[("Accept-Encoding", "br;q=0, gzip")]).await;

    assert_eq!(
        headers.get("content-encoding").unwrap().to_str().unwrap(),
        "gzip",
    );
}

// ── #3: SPA fallback cache control ─────────────────────────────────────────

#[r2e_core::test]
async fn spa_fallback_uses_no_cache() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) = get(app, "/some/unknown/route").await;
    let cc = headers.get("cache-control").unwrap().to_str().unwrap();

    assert_eq!(cc, "no-cache");
}

#[r2e_core::test]
async fn direct_index_uses_default_cache() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) = get(app, "/index.html").await;
    let cc = headers.get("cache-control").unwrap().to_str().unwrap();

    assert!(cc.contains("max-age=3600"));
}

#[r2e_core::test]
async fn custom_fallback_cache_control() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .fallback_cache_control("no-store")
            .build(),
    )
    .await;

    let (_, headers, _) = get(app, "/some/route").await;
    let cc = headers.get("cache-control").unwrap().to_str().unwrap();

    assert_eq!(cc, "no-store");
}

// ── #4: Content-Length ─────────────────────────────────────────────────────

#[r2e_core::test]
async fn content_length_present() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    let (_, headers, body) = get(app, "/style.css").await;
    let cl: usize = headers
        .get("content-length")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();

    assert_eq!(cl, body.len());
    assert!(cl > 0);
}

#[r2e_core::test]
async fn content_length_on_compressed_response() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) = get_with_headers(app, "/style.css", &[("Accept-Encoding", "gzip")]).await;

    assert!(headers.get("content-length").is_some());
}

// ── #5: (hex encoding is internal — covered by ETag tests above) ──────────

// ── #6: Range requests ─────────────────────────────────────────────────────

#[r2e_core::test]
async fn range_request_returns_206() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    let (status, headers, body) =
        get_with_headers(app, "/style.css", &[("Range", "bytes=0-3")]).await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, "body");
    assert_eq!(
        headers.get("content-length").unwrap().to_str().unwrap(),
        "4",
    );
    let cr = headers.get("content-range").unwrap().to_str().unwrap();
    assert!(cr.starts_with("bytes 0-3/"));
}

#[r2e_core::test]
async fn range_suffix_request() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    // "body { margin: 0; }\n" — last 4 bytes = "}\n" ... let's request last 3
    let (status, headers, body) =
        get_with_headers(app, "/style.css", &[("Range", "bytes=-3")]).await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body.len(), 3);
    assert!(headers.get("content-range").is_some());
}

#[r2e_core::test]
async fn range_open_end() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    // Request from byte 5 to end: "{ margin: 0; }\n"
    let (status, _, body) = get_with_headers(app, "/style.css", &[("Range", "bytes=5-")]).await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert!(body.starts_with("{ margin"));
}

#[r2e_core::test]
async fn invalid_range_returns_416() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    let (status, headers, _) =
        get_with_headers(app, "/style.css", &[("Range", "bytes=9999-")]).await;

    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    let cr = headers.get("content-range").unwrap().to_str().unwrap();
    assert!(cr.starts_with("bytes */"));
}

#[r2e_core::test]
async fn accept_ranges_header_present() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;

    let (_, headers, _) = get(app, "/style.css").await;
    assert_eq!(
        headers.get("accept-ranges").unwrap().to_str().unwrap(),
        "bytes",
    );
}

#[r2e_core::test]
async fn no_accept_ranges_on_compressed() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (_, headers, _) = get_with_headers(app, "/style.css", &[("Accept-Encoding", "br")]).await;

    assert!(headers.get("accept-ranges").is_none());
}

#[r2e_core::test]
async fn range_ignored_for_compressed_response() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;

    let (status, headers, _) = get_with_headers(
        app,
        "/style.css",
        &[("Accept-Encoding", "br"), ("Range", "bytes=0-3")],
    )
    .await;

    // Should be 200 (full compressed), not 206
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get("content-encoding").unwrap().to_str().unwrap(),
        "br",
    );
}

// ── Range edge cases (`parse_byte_range`) ──────────────────────────────────

/// `style.css` is `"body { margin: 0; }\n"`: 20 bytes.
const STYLE_CSS: &str = "body { margin: 0; }\n";

async fn range_get(range: &str) -> (StatusCode, HeaderMap, String) {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .compression(false)
            .build(),
    )
    .await;
    get_with_headers(app, "/style.css", &[("Range", range)]).await
}

#[r2e_core::test]
async fn range_edge_cases_are_satisfied_or_clamped() {
    let len = STYLE_CSS.len();
    assert_eq!(len, 20);
    // (header, expected body, expected content-range)
    let cases: &[(&str, &str, &str)] = &[
        ("bytes=0-0", "b", "bytes 0-0/20"),
        ("bytes=3-3", "y", "bytes 3-3/20"),
        ("bytes=0-19", STYLE_CSS, "bytes 0-19/20"),
        // End past the file is clamped to the last byte.
        ("bytes=15-999", &STYLE_CSS[15..], "bytes 15-19/20"),
        ("bytes=0-20", STYLE_CSS, "bytes 0-19/20"),
        ("bytes=19-", "\n", "bytes 19-19/20"),
        // Suffix ranges: last N bytes, N == len is the whole file.
        ("bytes=-1", "\n", "bytes 19-19/20"),
        ("bytes=-20", STYLE_CSS, "bytes 0-19/20"),
    ];
    for &(range, body, content_range) in cases {
        let (status, headers, got) = range_get(range).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(got, body, "{range}");
        assert_eq!(
            headers.get("content-range").unwrap().to_str().unwrap(),
            content_range,
            "{range}",
        );
        assert_eq!(
            headers.get("content-length").unwrap().to_str().unwrap(),
            body.len().to_string(),
            "{range}",
        );
    }
}

#[r2e_core::test]
async fn unsatisfiable_ranges_return_416() {
    for range in [
        "bytes=20-",     // start == len
        "bytes=20-25",   // start == len, bounded
        "bytes=5-2",     // end < start
        "bytes=-0",      // empty suffix
        "bytes=-21",     // suffix longer than the file
        "bytes=0-1,3-4", // multi-range is not supported
        "items=0-1",     // unknown unit
    ] {
        let (status, headers, _) = range_get(range).await;
        assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE, "{range}");
        assert_eq!(
            headers.get("content-range").unwrap().to_str().unwrap(),
            "bytes */20",
            "{range}",
        );
    }
}

#[r2e_core::test]
async fn positive_quality_encoding_accepted() {
    let app = make_app(EmbeddedFrontend::new::<TestAssets>()).await;
    let (_, headers, _) =
        get_with_headers(app, "/style.css", &[("Accept-Encoding", "br;q=0.5")]).await;
    assert_eq!(
        headers.get("content-encoding").unwrap().to_str().unwrap(),
        "br",
    );
}
