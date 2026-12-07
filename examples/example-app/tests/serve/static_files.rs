//! `EmbeddedFrontend` (r2e-static) on the serve path: an embedded file is
//! served with its content type and cache policy, an unknown client-side
//! route falls back to `index.html`, an unknown `/api/` path stays a 404, and
//! controller routes keep winning over the fallback.
//!
//! No `enabled = false` case: `EmbeddedFrontend` has `type Config = ()` and no
//! `CONFIG_PREFIX`, so there is no gate to exercise.

use r2e::prelude::*;
use r2e::r2e_static::EmbeddedFrontend;

use crate::support::Served;

#[derive(r2e::r2e_static::rust_embed::Embed, Clone)]
#[crate_path = "r2e::r2e_static::rust_embed"]
#[folder = "tests/serve/assets"]
struct ServeAssets;

#[r2e::test]
async fn embedded_files_and_the_spa_fallback_are_served_on_the_wire() {
    let app = AppBuilder::new()
        .plugin(EmbeddedFrontend::new::<ServeAssets>())
        .build_state()
        .await
        .register_controller::<crate::support::PingController>();
    let served = Served::start(app).await;

    // An embedded file, with its MIME type and the immutable `assets/` policy.
    let asset = served.get("/assets/app.js").await;
    assert_eq!(asset.status, 200, "{}", asset.text());
    assert!(asset.text().contains("serve-e2e asset"), "{}", asset.text());
    assert!(
        asset
            .header("content-type")
            .is_some_and(|ct| ct.contains("javascript")),
        "{:?}",
        asset.headers
    );
    assert!(
        asset
            .header("cache-control")
            .is_some_and(|cc| cc.contains("immutable")),
        "{:?}",
        asset.headers
    );

    // The root and an unknown client-side route both get index.html.
    for path in ["/", "/some/client/route"] {
        let page = served.get(path).await;
        assert_eq!(page.status, 200, "{path}: {}", page.text());
        assert!(page.text().contains("serve-e2e spa"), "{path}: {}", page.text());
        assert!(
            page.header("content-type").is_some_and(|ct| ct.contains("text/html")),
            "{path}: {:?}",
            page.headers
        );
    }

    // The default `api/` exclusion: no SPA page for an unknown API path …
    assert_eq!(served.get("/api/missing").await.status, 404);
    // … and a controller route is not shadowed by the fallback.
    let ping = served.get("/api/ping").await;
    assert_eq!(ping.status, 200);
    assert_eq!(ping.text(), "pong");

    served.stop().await;
}
