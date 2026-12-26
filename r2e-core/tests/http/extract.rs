//! Bridge-overlap invariant probes for the extraction layer
//! (`src/extract.rs`).
//!
//! `assert_unambiguous_extractor` compiles iff a type has exactly one
//! extraction route (one inferable marker) against a given state. These
//! tests pin the two sanctioned routes — the blanket `ViaAxum` bridge for
//! plain axum extractors and direct `ViaBean` impls for bean-backed
//! extractors — including their `Option<T>` forms, whose marker selection is
//! the historically fragile part (see the module docs in `src/extract.rs`).
//! The negative case (a type with BOTH routes → E0283) is pinned in
//! `r2e-compile-tests/compile-fail/extractor_dual_route_*.rs`.

use std::collections::HashMap;
use std::convert::Infallible;

use r2e_core::http::extract::{MatchedPath, Query};
use r2e_core::http::header::{HeaderMap, Parts};
use r2e_core::type_list::{HCons, HNil, HasBean};
use r2e_core::web::extract::{
    assert_unambiguous_extractor, FromRequestPartsVia, OptionalFromRequestPartsVia, ViaBean,
};

/// A bean backing the test extractor.
#[derive(Clone)]
pub struct TenantRegistry;

/// A bean-backed request-scoped extractor, written exactly like
/// `AuthenticatedUser`: R2E's `*Via` traits only, witness parked in
/// `ViaBean`, no axum impls.
#[derive(Clone)]
#[allow(dead_code)]
pub struct TenantId(pub String);

impl<S, I> FromRequestPartsVia<S, ViaBean<I>> for TenantId
where
    S: HasBean<TenantRegistry, I> + Send + Sync,
    I: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts_via(_parts: &mut Parts, state: &S) -> Result<Self, Infallible> {
        let TenantRegistry = state.get_bean();
        Ok(TenantId("tenant".to_string()))
    }
}

impl<S, I> OptionalFromRequestPartsVia<S, ViaBean<I>> for TenantId
where
    S: HasBean<TenantRegistry, I> + Send + Sync,
    I: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts_via(
        _parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Infallible> {
        let TenantRegistry = state.get_bean();
        Ok(Some(TenantId("tenant".to_string())))
    }
}

type TestState = HCons<TenantRegistry, HNil>;

#[test]
fn bean_backed_extractor_route_is_unambiguous() {
    assert_unambiguous_extractor::<TestState, TenantId, _>();
    assert_unambiguous_extractor::<TestState, Option<TenantId>, _>();
}

#[test]
fn plain_axum_extractor_route_is_unambiguous() {
    assert_unambiguous_extractor::<TestState, HeaderMap, _>();
    assert_unambiguous_extractor::<TestState, Query<HashMap<String, String>>, _>();
    // `Option<T>` for a plain axum extractor resolves through axum's own
    // `FromRequestParts for Option<T> where T: OptionalFromRequestParts`
    // under the `ViaAxum` bridge (NOT through `ViaOpt`).
    assert_unambiguous_extractor::<TestState, Option<MatchedPath>, _>();
}

#[test]
fn request_head_exposes_the_path_and_the_query_string() {
    use r2e_core::http::{Extensions, Method, Uri};
    use r2e_core::web::request_head::RequestHead;

    let method = Method::GET;
    let headers = HeaderMap::new();
    let extensions = Extensions::new();
    let with_query: Uri = "/items?page=2&q=x".parse().unwrap();
    let head = RequestHead {
        method: &method,
        uri: &with_query,
        headers: &headers,
        extensions: &extensions,
        path_params: r2e_core::PathParams::EMPTY,
        peer_addr: None,
    };
    assert_eq!(head.path(), "/items");
    assert_eq!(head.query_string(), Some("page=2&q=x"));

    let bare: Uri = "/items".parse().unwrap();
    let head = RequestHead { uri: &bare, ..head };
    assert_eq!(head.query_string(), None);
}

#[r2e_core::test]
async fn stateless_and_stateful_extraction_probes_dispatch_correctly() {
    use r2e_core::http::extract::{FromRequestParts, Request};
    use r2e_core::http::{Body, Json};
    use r2e_core::type_list::BeanLookup;
    use r2e_core::web::extract::{
        ExtractBodyPartsStateless as _, ExtractBodyProbe, ExtractBodyStateless as _,
        ExtractBodyWithState as _, ExtractPartsProbe, ExtractPartsStateless as _,
        ExtractPartsWithState as _,
    };

    #[derive(Clone)]
    struct SecretTag(&'static str);

    struct NeedsState(&'static str);
    impl<S: Send + Sync + BeanLookup> FromRequestParts<S> for NeedsState {
        type Rejection = Infallible;
        async fn from_request_parts(_parts: &mut Parts, state: &S) -> Result<Self, Infallible> {
            Ok(NeedsState(state.bean_ref::<SecretTag>().unwrap().0))
        }
    }

    let state = HCons {
        head: SecretTag("from-state"),
        tail: HNil,
    };

    // 1. Stateless parts extractor (`Query`) hits `ExtractPartsStateless`.
    let req = Request::builder().uri("/?k=v").body(Body::empty()).unwrap();
    let (mut parts, _) = req.into_parts();
    let Query(map): Query<HashMap<String, String>> =
        (&ExtractPartsProbe::<Query<HashMap<String, String>>>::new())
            .extract(&mut parts, &state)
            .await
            .unwrap();
    assert_eq!(map.get("k").map(String::as_str), Some("v"));

    // 2. Stateful parts extractor (`NeedsState`) falls back to `ExtractPartsWithState`.
    let tag: NeedsState = (&ExtractPartsProbe::<NeedsState>::new())
        .extract(&mut parts, &state)
        .await
        .unwrap();
    assert_eq!(tag.0, "from-state");

    // 3. Stateless body extractor (`Json`) hits `ExtractBodyStateless` (tier 1).
    let req = Request::builder()
        .header("content-type", "application/json")
        .body(Body::from(r#"{"a":1}"#))
        .unwrap();
    let Json(val): Json<serde_json::Value> = (&&ExtractBodyProbe::<Json<serde_json::Value>>::new())
        .extract(req, &state)
        .await
        .unwrap();
    assert_eq!(val["a"], 1);

    // 4. Stateless parts extractor in trailing body position (`Query`) hits tier 2.
    let req = Request::builder().uri("/?x=42").body(Body::empty()).unwrap();
    let Query(q): Query<HashMap<String, String>> =
        (&&ExtractBodyProbe::<Query<HashMap<String, String>>>::new())
            .extract(req, &state)
            .await
            .unwrap();
    assert_eq!(q.get("x").map(String::as_str), Some("42"));

    // 5. Stateful extractor in trailing body position (`NeedsState`) hits tier 3.
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let tag2: NeedsState = (&&ExtractBodyProbe::<NeedsState>::new())
        .extract(req, &state)
        .await
        .unwrap();
    assert_eq!(tag2.0, "from-state");
}
