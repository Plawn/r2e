//! The static OpenAPI contracts R2E's own types declare: the media type,
//! schema and rejection kinds of every framework body extractor
//! (`RequestBodySchema`), the response contents of every framework response
//! type (`ResponseBodySchema`), the `ErrorSchema` defaults and their
//! `ErrorSchemaInfo` capture, and the `#[derive(Params)]` schema probes.
//!
//! The routes macro and the OpenAPI builder read these tables verbatim, so a
//! wrong entry is a wrong spec — each impl is pinned here directly.

use std::borrow::Cow;

use r2e_core::di::meta::{RequestBodySchema, ResponseBodySchema, ResponseContent, OCTET_STREAM};
use r2e_core::error::{ErrorSchema, ErrorSchemaInfo, HttpError, RejectionKind};
use r2e_core::http::{
    Bytes, Form, HeaderMap, Html, Json, Redirect, Sse, StatusCode,
};

/// `(content_type, schema name)` of each response content, for comparison.
fn shape(contents: Vec<ResponseContent>) -> Vec<(String, Option<String>)> {
    contents
        .into_iter()
        .map(|c| (c.content_type, c.schema.map(|(name, _)| name)))
        .collect()
}

fn text() -> Vec<(String, Option<String>)> {
    vec![("text/plain".to_owned(), None)]
}

fn binary() -> Vec<(String, Option<String>)> {
    vec![(OCTET_STREAM.to_owned(), None)]
}

// ── Request bodies ─────────────────────────────────────────────────────────

#[derive(schemars::JsonSchema, serde::Deserialize)]
#[allow(dead_code)]
struct Payload {
    name: String,
}

#[test]
fn json_request_body_documents_its_schema_and_kinds() {
    assert_eq!(<Json<Payload> as RequestBodySchema>::content_type(), "application/json");
    let kinds = <Json<Payload> as RequestBodySchema>::rejection_kinds();
    assert_eq!(
        kinds,
        vec![
            RejectionKind::MissingContentType,
            RejectionKind::PayloadTooLarge,
            RejectionKind::BodyRead,
            RejectionKind::MalformedBody,
            RejectionKind::InvalidBody,
        ]
    );
    #[cfg(feature = "openapi")]
    {
        let (name, schema) =
            <Json<Payload> as RequestBodySchema>::body_schema().expect("Json<T> has a schema");
        assert_eq!(name, "Payload");
        assert_eq!(schema["properties"]["name"]["type"], "string");
    }
}

#[test]
fn bytes_request_body_is_octet_stream() {
    assert_eq!(<Bytes as RequestBodySchema>::content_type(), OCTET_STREAM);
    assert!(<Bytes as RequestBodySchema>::body_schema().is_none());
    assert_eq!(
        <Bytes as RequestBodySchema>::rejection_kinds(),
        vec![RejectionKind::PayloadTooLarge, RejectionKind::BodyRead]
    );
}

#[test]
fn string_request_body_is_text_plain() {
    assert_eq!(<String as RequestBodySchema>::content_type(), "text/plain");
    assert_eq!(
        <String as RequestBodySchema>::rejection_kinds(),
        vec![
            RejectionKind::PayloadTooLarge,
            RejectionKind::BodyRead,
            RejectionKind::MalformedBody,
        ]
    );
}

#[test]
fn form_request_body_is_urlencoded() {
    assert_eq!(
        <Form<Payload> as RequestBodySchema>::content_type(),
        "application/x-www-form-urlencoded"
    );
    assert!(<Form<Payload> as RequestBodySchema>::body_schema().is_none());
    assert_eq!(
        <Form<Payload> as RequestBodySchema>::rejection_kinds(),
        vec![
            RejectionKind::UnsupportedMediaType,
            RejectionKind::PayloadTooLarge,
            RejectionKind::BodyRead,
            RejectionKind::InvalidBody,
        ]
    );
}

#[cfg(feature = "multipart")]
mod multipart {
    use r2e_core::di::meta::{MultipartSchema, RequestBodySchema};
    use r2e_core::error::RejectionKind;
    use r2e_core::web::multipart::{Multipart, TypedMultipart};

    struct Upload;

    impl MultipartSchema for Upload {
        fn multipart_schema() -> serde_json::Value {
            serde_json::json!({ "type": "object", "properties": { "file": { "type": "string", "format": "binary" } } })
        }
        fn schema_name() -> &'static str {
            "Upload"
        }
    }

    fn base_kinds() -> Vec<RejectionKind> {
        vec![
            RejectionKind::UnsupportedMediaType,
            RejectionKind::PayloadTooLarge,
            RejectionKind::MalformedBody,
        ]
    }

    #[test]
    fn multipart_request_body_is_form_data() {
        assert_eq!(<Multipart as RequestBodySchema>::content_type(), "multipart/form-data");
        assert!(<Multipart as RequestBodySchema>::body_schema().is_none());
        assert_eq!(<Multipart as RequestBodySchema>::rejection_kinds(), base_kinds());
    }

    #[test]
    fn typed_multipart_documents_the_form_schema() {
        assert_eq!(
            <TypedMultipart<Upload> as RequestBodySchema>::content_type(),
            "multipart/form-data"
        );
        let (name, schema) = <TypedMultipart<Upload> as RequestBodySchema>::body_schema()
            .expect("TypedMultipart documents its form");
        assert_eq!(name, "Upload");
        assert_eq!(schema["properties"]["file"]["format"], "binary");
        let mut expected = base_kinds();
        expected.push(RejectionKind::InvalidBody);
        assert_eq!(
            <TypedMultipart<Upload> as RequestBodySchema>::rejection_kinds(),
            expected
        );
    }
}

// ── Response bodies ────────────────────────────────────────────────────────

#[derive(schemars::JsonSchema, serde::Serialize)]
#[allow(dead_code)]
struct Reply {
    id: u64,
}

#[test]
fn json_response_is_application_json() {
    let contents = <Json<Reply> as ResponseBodySchema>::response_contents();
    #[cfg(feature = "openapi")]
    assert_eq!(
        shape(contents),
        vec![("application/json".to_owned(), Some("Reply".to_owned()))]
    );
    #[cfg(not(feature = "openapi"))]
    assert_eq!(shape(contents), vec![("application/json".to_owned(), None)]);
}

#[test]
fn text_responses_are_text_plain() {
    assert_eq!(shape(<String as ResponseBodySchema>::response_contents()), text());
    assert_eq!(shape(<&'static str as ResponseBodySchema>::response_contents()), text());
    assert_eq!(
        shape(<Cow<'static, str> as ResponseBodySchema>::response_contents()),
        text()
    );
}

#[test]
fn html_response_is_text_html() {
    assert_eq!(
        shape(<Html<String> as ResponseBodySchema>::response_contents()),
        vec![("text/html".to_owned(), None)]
    );
}

#[test]
fn binary_responses_are_octet_stream() {
    assert_eq!(shape(<Bytes as ResponseBodySchema>::response_contents()), binary());
    assert_eq!(shape(<Vec<u8> as ResponseBodySchema>::response_contents()), binary());
}

#[test]
fn bodyless_responses_document_no_content() {
    assert!(<() as ResponseBodySchema>::response_contents().is_empty());
    assert!(<StatusCode as ResponseBodySchema>::response_contents().is_empty());
    assert!(<Redirect as ResponseBodySchema>::response_contents().is_empty());
}

#[test]
fn sse_response_is_an_untyped_event_stream() {
    assert_eq!(
        shape(<Sse<()> as ResponseBodySchema>::response_contents()),
        vec![("text/event-stream".to_owned(), None)]
    );
}

#[test]
fn wrappers_document_their_body() {
    assert_eq!(
        shape(<Result<String, HttpError> as ResponseBodySchema>::response_contents()),
        text()
    );
    assert_eq!(
        shape(<(StatusCode, String) as ResponseBodySchema>::response_contents()),
        text()
    );
    assert_eq!(
        shape(<(HeaderMap, Bytes) as ResponseBodySchema>::response_contents()),
        binary()
    );
    assert_eq!(
        shape(<(StatusCode, HeaderMap, Html<String>) as ResponseBodySchema>::response_contents()),
        vec![("text/html".to_owned(), None)]
    );
}

// ── ErrorSchema defaults and ErrorSchemaInfo ───────────────────────────────

/// An envelope that overrides nothing but the mandatory `body_schema`.
struct Plain;

impl ErrorSchema for Plain {
    fn body_schema() -> Option<(String, serde_json::Value)> {
        Some(("PlainBody".to_owned(), serde_json::json!({ "type": "object" })))
    }
}

/// An envelope with no body, a per-kind body and extra statuses.
struct Rich;

impl ErrorSchema for Rich {
    fn body_schema() -> Option<(String, serde_json::Value)> {
        None
    }
    fn body_schema_for(kind: RejectionKind) -> Option<(String, serde_json::Value)> {
        (kind == RejectionKind::Validation)
            .then(|| ("RichValidation".to_owned(), serde_json::json!({ "type": "array" })))
    }
    fn extra_statuses() -> Vec<(StatusCode, &'static str)> {
        vec![(StatusCode::NOT_FOUND, "Not found"), (StatusCode::BAD_GATEWAY, "Upstream down")]
    }
}

#[test]
fn error_schema_defaults_add_nothing() {
    assert!(<Plain as ErrorSchema>::body_schema_for(RejectionKind::Validation).is_none());
    assert!(<Plain as ErrorSchema>::extra_statuses().is_empty());
    assert!(!<Plain as ErrorSchema>::opaque_passthrough());
    assert_eq!(
        <Plain as ErrorSchema>::status_of(RejectionKind::InvalidBody),
        RejectionKind::InvalidBody.default_status()
    );
}

#[test]
fn info_falls_back_to_the_envelope_body() {
    let info = ErrorSchemaInfo::of::<Plain>();
    let (name, _) = info
        .body_schema_for(RejectionKind::Validation)
        .expect("falls back to body_schema");
    assert_eq!(name, "PlainBody");
    assert!(info.extra_statuses().is_empty());
    assert!(!info.opaque_passthrough());
}

#[test]
fn info_prefers_the_per_kind_body_and_keeps_none() {
    let info = ErrorSchemaInfo::of::<Rich>();
    let (name, schema) = info
        .body_schema_for(RejectionKind::Validation)
        .expect("per-kind body");
    assert_eq!(name, "RichValidation");
    assert_eq!(schema["type"], "array");
    // No per-kind body and no envelope body: undocumented.
    assert!(info.body_schema_for(RejectionKind::InvalidBody).is_none());
    assert!(info.body_schema().is_none());
}

#[test]
fn info_carries_the_extra_statuses() {
    let info = ErrorSchemaInfo::of::<Rich>();
    assert_eq!(
        info.extra_statuses(),
        vec![(StatusCode::NOT_FOUND, "Not found"), (StatusCode::BAD_GATEWAY, "Upstream down")]
    );
}

#[test]
fn info_carries_opaque_passthrough() {
    assert!(ErrorSchemaInfo::of::<HttpError>().opaque_passthrough());
    assert!(!ErrorSchemaInfo::of::<Rich>().opaque_passthrough());
}

// ── Params probes ──────────────────────────────────────────────────────────

mod params_probes {
    #[allow(unused_imports)]
    use r2e_core::web::params::{__NoParamSchema, __NoParamsMeta, __ParamMetaProbe, __ParamSchemaProbe};
    use std::marker::PhantomData;

    struct NotParams;

    #[test]
    fn a_type_without_params_metadata_has_no_param_infos() {
        assert!((&__ParamMetaProbe::<NotParams>(PhantomData)).param_infos().is_empty());
    }

    #[test]
    fn a_type_without_json_schema_has_no_param_schema() {
        assert!((&__ParamSchemaProbe::<NotParams>(PhantomData)).param_schema().is_none());
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn a_json_schema_type_has_an_inline_param_schema() {
        let schema = (&__ParamSchemaProbe::<u32>(PhantomData))
            .param_schema()
            .expect("u32 has a schema");
        assert_eq!(schema["type"], "integer");
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn param_schema_of_inlines_and_rejects_recursive_types() {
        use r2e_core::di::meta::param_schema_of;

        #[derive(schemars::JsonSchema)]
        #[allow(dead_code)]
        struct Inner {
            v: bool,
        }
        #[derive(schemars::JsonSchema)]
        #[allow(dead_code)]
        struct Outer {
            inner: Inner,
        }
        #[derive(schemars::JsonSchema)]
        #[allow(dead_code)]
        struct Node {
            next: Option<Box<Node>>,
        }

        let outer = param_schema_of::<Outer>().expect("inlinable");
        assert_eq!(outer["properties"]["inner"]["properties"]["v"]["type"], "boolean");
        assert!(outer.get("$defs").is_none());
        assert!(param_schema_of::<Node>().is_none(), "a recursive type cannot be inlined");
    }
}
