//! `#[routes]` output is warning-clean under `#![deny(warnings)]` (#1506).
//!
//! The generated extraction code probes each extractor's rejection through
//! autoref specialisation (`ToRejectionTyped` / `ToRejectionOpaque`), the
//! error projection (`ProjectEnvelope` / `ProjectFallback`) and validation
//! (`__DoValidate` / `__SkipValidate`). Each probe imports two traits and only
//! ever resolves through one of them, so the other is unused; every such
//! import now carries `#[allow(unused_imports)]`. A downstream crate building
//! with `-D warnings` cannot silence the lint on generated code without also
//! hiding its own unused imports.
//!
//! Caveat: on the pinned toolchain this file also compiled *before* the
//! allows were added. The `use` path starts with the crate-path tokens
//! (`::r2e`), which carry the attribute macro's call-site span, so rustc
//! treats the lint as coming from an external macro and drops it. The same
//! probe written by hand is reported. The file stays as the guard for any
//! toolchain or codegen change that lets the lint through.
//!
//! The assertion is the compilation itself: this file denies every warning,
//! and the controller below exercises `Path`, `Query` and `Json` parameters,
//! a `Result` return type (the projection probe).
#![deny(warnings)]

use r2e::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Filter {
    #[allow(dead_code)]
    q: Option<String>,
}

#[derive(Deserialize)]
struct Body {
    name: String,
}

#[controller(path = "/hygiene")]
struct HygieneController;

#[routes]
impl HygieneController {
    #[get("/{id}")]
    async fn by_path(&self, Path(id): Path<u64>) -> String {
        id.to_string()
    }

    #[get("/")]
    async fn by_query(&self, Query(_filter): Query<Filter>) -> &'static str {
        "ok"
    }

    #[post("/")]
    async fn by_body(&self, Json(body): Json<Body>) -> Json<String> {
        Json(body.name)
    }

    #[put("/{id}")]
    async fn mixed(
        &self,
        Path(id): Path<u64>,
        Query(_filter): Query<Filter>,
        Json(body): Json<Body>,
    ) -> Result<String, HttpError> {
        Ok(format!("{id}:{}", body.name))
    }
}

#[r2e::test]
async fn routes_are_wired() {
    let router = AppBuilder::new()
        .build_state()
        .await
        .register_controller::<HygieneController>()
        .build();
    let _ = router;
}
