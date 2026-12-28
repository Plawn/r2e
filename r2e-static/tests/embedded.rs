use r2e_core::http::body::to_bytes;
use r2e_core::http::{Body, HeaderMap, Request, Routes, StatusCode};
use r2e_static::{rust_embed, EmbeddedFrontend};
use tower::ServiceExt;

#[derive(rust_embed::Embed, Clone)]
#[folder = "tests/fixtures"]
pub struct TestAssets;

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

/// With a base path the plugin is nested under it instead of being the
/// application's fallback: `<base>` and `<base>/` are the index, and a
/// request outside the prefix is the framework's 404, not the plugin's.
#[r2e_core::test]
async fn base_path_serves_the_prefix_with_and_without_trailing_slash() {
    let app = make_app(
        EmbeddedFrontend::builder::<TestAssets>()
            .base_path("/docs")
            .build(),
    )
    .await;

    for path in ["/docs", "/docs/"] {
        let (status, _, body) = get(app.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains("<h1>Hello</h1>"), "{path}");
    }
    let (status, _, body) = get(app.clone(), "/docs/deep/link").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h1>Hello</h1>"));
    let (status, _, body) = get(app.clone(), "/docs/assets/app.abc123.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("<h1>Hello</h1>"));

    let (status, _, body) = get(app, "/elsewhere").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(body, "Not Found", "the 404 outside the prefix is not the plugin's");
}

/// A plugin with a base path does not take the application's fallback, so a
/// second fallback can be registered next to it (it used to panic at boot).
#[r2e_core::test]
async fn base_path_leaves_the_application_fallback_free() {
    let app = r2e_core::AppBuilder::new()
        .plugin(
            EmbeddedFrontend::builder::<TestAssets>()
                .base_path("/docs")
                .build(),
        )
        .build_state()
        .await
        .register_routes(Routes::new().fallback(
            |_, _: Request| async { (StatusCode::IM_A_TEAPOT, "mine") },
        ))
        .build();

    let (status, _, _) = get(app.clone(), "/docs/style.css").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, body) = get(app, "/elsewhere").await;
    assert_eq!(status, StatusCode::IM_A_TEAPOT);
    assert_eq!(body, "mine");
}

/// `mount` answers `<prefix>` and `<prefix>/`: no second route is needed for
/// the trailing slash, which a hand-nested `into_routes` does not receive.
#[r2e_core::test]
async fn mount_serves_the_prefix_with_and_without_trailing_slash() {
    let nested = Routes::new().nest(
        "/ui",
        EmbeddedFrontend::new::<TestAssets>().into_routes(),
    );
    let (status, _, _) = get(nested.clone(), "/ui").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = get(nested, "/ui/").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the limit `mount` exists for"
    );

    let app = EmbeddedFrontend::new::<TestAssets>().mount("ui/");
    for path in ["/ui", "/ui/", "/ui/deep/link"] {
        let (status, _, body) = get(app.clone(), path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains("<h1>Hello</h1>"), "{path}");
    }
    let (status, _, _) = get(app, "/ui/assets/app.abc123.js").await;
    assert_eq!(status, StatusCode::OK);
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


// ── Served from a controller (`StaticFiles` bean) ───────────────────────────

mod guarded {
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use r2e_core::http::extract::Path;
    use r2e_core::http::header::{HeaderValue, X_FRAME_OPTIONS};
    use r2e_core::http::{HeaderMap, Response, Routes, StatusCode};
    use r2e_core::prelude::*;
    use r2e_core::{AppBuilder, GuardContext, Identity};
    use r2e_static::StaticFiles;

    use super::{get, get_with_headers, TestAssets};

    /// Stands for the application's settings: a bean, known once the graph is
    /// resolved.
    #[derive(Clone)]
    pub struct ConsoleSettings {
        enabled: Arc<AtomicBool>,
    }

    /// 404 while the console is switched off. Its bean is a field, injected
    /// when the controller is registered.
    #[derive(DecoratorBean)]
    pub struct ConsoleEnabled {
        #[inject]
        settings: ConsoleSettings,
    }

    impl<I: Identity> Guard<I> for ConsoleEnabled {
        async fn check(&self, _ctx: &GuardContext<'_, I>) -> Result<(), Rejection> {
            if self.settings.enabled.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(GuardError::new(StatusCode::NOT_FOUND, "console disabled").into())
            }
        }
    }

    /// Response headers of every page, as an interceptor.
    pub struct FrameDeny;

    impl SelfBuilt for FrameDeny {}

    impl Interceptor<Response> for FrameDeny {
        fn around<F, Fut>(
            &self,
            _ctx: InterceptorContext,
            next: F,
        ) -> impl Future<Output = Response> + Send
        where
            F: FnOnce() -> Fut + Send,
            Fut: Future<Output = Response> + Send,
        {
            async move {
                let mut response = next().await;
                response
                    .headers_mut()
                    .insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
                response
            }
        }
    }

    #[controller(path = "/console")]
    pub struct ConsoleController {
        #[inject]
        files: StaticFiles<TestAssets>,
    }

    #[routes]
    #[guard(ConsoleEnabled::spec())]
    #[intercept(FrameDeny)]
    impl ConsoleController {
        #[get("/")]
        async fn index(&self, headers: HeaderMap) -> Response {
            self.files.serve("", &headers)
        }

        #[get("/{*path}")]
        async fn file(&self, Path(path): Path<String>, headers: HeaderMap) -> Response {
            self.files.serve(&path, &headers)
        }
    }

    /// `NormalizePath` is what makes `/console/` reach the `"/"` route: a
    /// controller prefix alone answers `/console`, like any other controller.
    async fn app(enabled: bool) -> (Routes, ConsoleSettings) {
        let settings = ConsoleSettings {
            enabled: Arc::new(AtomicBool::new(enabled)),
        };
        let routes = AppBuilder::new()
            .plugin(r2e_core::builtins::NormalizePath)
            .provide(settings.clone())
            .provide(StaticFiles::<TestAssets>::new())
            .build_state()
            .await
            .register_controller::<ConsoleController>()
            .build();
        (routes, settings)
    }

    #[r2e_core::test]
    async fn a_controller_serves_the_files_under_its_prefix() {
        let (app, _) = app(true).await;

        for path in ["/console", "/console/", "/console/deep/link"] {
            let (status, headers, body) = get(app.clone(), path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body.contains("<h1>Hello</h1>"), "{path}");
            assert_eq!(headers.get("x-frame-options").unwrap(), "DENY", "{path}");
        }

        let (status, headers, body) = get(app.clone(), "/console/style.css").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("body { margin: 0; }"));
        assert_eq!(headers.get("content-type").unwrap(), "text/css");
        assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");

        // Conditional requests go through the same code as the plugin's.
        let etag = headers.get("etag").unwrap().to_str().unwrap().to_owned();
        let (status, headers, _) =
            get_with_headers(app.clone(), "/console/style.css", &[("if-none-match", &etag)]).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");

        // Nothing outside the prefix: the application's 404 is untouched.
        let (status, _, body) = get(app, "/elsewhere").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("<h1>Hello</h1>"));
    }

    #[r2e_core::test]
    async fn the_guard_reads_its_bean_on_every_request() {
        let (app, settings) = app(false).await;

        for path in ["/console", "/console/", "/console/style.css"] {
            let (status, _, body) = get(app.clone(), path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert!(!body.contains("Hello") && !body.contains("margin"), "{path}");
        }

        settings.enabled.store(true, Ordering::SeqCst);
        let (status, _, _) = get(app, "/console/style.css").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[r2e_core::test]
    async fn configured_takes_the_builder_options() {
        let files = StaticFiles::<TestAssets>::configured(|files| files.spa_fallback(false));
        let headers = HeaderMap::new();
        assert_eq!(files.serve("missing.css", &headers).status(), StatusCode::NOT_FOUND);
        assert_eq!(files.serve("/style.css", &headers).status(), StatusCode::OK);
        assert_eq!(files.serve("", &headers).status(), StatusCode::OK);
    }
}
