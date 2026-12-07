//! `OpenApiPlugin` on the serve path: `/openapi.json` documents the served
//! controller and `/docs` serves the UI; `openapi.enabled: false` removes both
//! from the listener while the app's own routes keep answering.

use r2e::config::R2eConfig;
use r2e::prelude::*;
use r2e::r2e_openapi::{OpenApiConfig, OpenApiPlugin};

use crate::support::{PingController, Served};

fn plugin() -> OpenApiPlugin {
    OpenApiPlugin::new(OpenApiConfig::new("Serve e2e", "1.2.3").with_docs_ui(true))
}

#[r2e::test]
async fn spec_and_docs_are_served_on_the_wire() {
    let app = AppBuilder::new()
        .plugin(plugin())
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    let spec = served.get("/openapi.json").await;
    assert_eq!(spec.status, 200, "{}", spec.text());
    let spec = spec.json();
    assert_eq!(spec["info"]["title"], "Serve e2e");
    assert_eq!(spec["info"]["version"], "1.2.3");
    assert!(
        spec["paths"]["/api/ping"]["get"].is_object(),
        "the served controller is documented: {}",
        spec["paths"]
    );

    let docs = served.get("/docs").await;
    assert_eq!(docs.status, 200);
    assert!(
        docs.header("content-type").is_some_and(|ct| ct.contains("text/html")),
        "{:?}",
        docs.headers
    );

    served.stop().await;
}

#[r2e::test]
async fn enabled_false_serves_neither_spec_nor_docs() {
    let config = R2eConfig::from_yaml_str("openapi:\n  enabled: false\n").unwrap();
    let app = AppBuilder::new()
        .override_config(config)
        .load_config::<()>()
        .plugin(plugin())
        .build_state()
        .await
        .register_controller::<PingController>();
    let served = Served::start(app).await;

    assert_eq!(served.get("/api/ping").await.status, 200);
    assert_eq!(served.get("/openapi.json").await.status, 404);
    assert_eq!(served.get("/docs").await.status, 404);

    served.stop().await;
}
