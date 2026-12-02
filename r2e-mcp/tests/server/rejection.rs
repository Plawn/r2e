//! `From<Rejection> for McpError`: the MCP leg of the #1072 error-projection
//! model. A guard / identity `Rejection` is projected by **kind** (the HTTP
//! status is only a fallback for unknown kinds).

use r2e_core::http::StatusCode;
use r2e_core::{HttpError, Rejection, RejectionKind};
use r2e_mcp::McpError;
use serde_json::json;

fn project(kind: RejectionKind) -> McpError {
    McpError::from(Rejection::new(kind, "boom"))
}

#[test]
fn auth_kinds_map_to_their_protocol_errors() {
    assert!(
        matches!(project(RejectionKind::Unauthenticated), McpError::Unauthorized(m) if m == "boom")
    );
    assert!(matches!(project(RejectionKind::Forbidden), McpError::Forbidden(m) if m == "boom"));
    assert!(matches!(project(RejectionKind::NotFound), McpError::NotFound(m) if m == "boom"));
}

#[test]
fn request_shape_kinds_map_to_invalid_params() {
    for kind in [
        RejectionKind::MissingContentType,
        RejectionKind::UnsupportedMediaType,
        RejectionKind::PayloadTooLarge,
        RejectionKind::BodyRead,
        RejectionKind::MalformedBody,
        RejectionKind::InvalidBody,
        RejectionKind::InvalidPath,
        RejectionKind::InvalidQuery,
        RejectionKind::InvalidForm,
        RejectionKind::InvalidHeader,
        RejectionKind::BadRequest,
        RejectionKind::Validation,
    ] {
        assert!(
            matches!(project(kind), McpError::InvalidParams(m) if m == "boom"),
            "{kind:?}"
        );
    }
}

#[test]
fn server_side_kinds_map_to_internal() {
    for kind in [
        RejectionKind::Internal,
        RejectionKind::Unavailable,
        RejectionKind::Timeout,
    ] {
        assert!(
            matches!(project(kind), McpError::Internal(m) if m == "boom"),
            "{kind:?}"
        );
    }
}

#[test]
fn conflict_and_rate_limit_are_tool_results_with_details() {
    let rejection =
        Rejection::new(RejectionKind::RateLimited, "slow down").with_details(json!({"retry_after": 30}));
    match McpError::from(rejection) {
        McpError::Tool { message, data } => {
            assert_eq!(message, "slow down");
            assert_eq!(data, Some(json!({"retry_after": 30})));
        }
        other => panic!("expected Tool, got {other:?}"),
    }
    assert!(matches!(
        project(RejectionKind::Conflict),
        McpError::Tool { .. }
    ));
}

#[test]
fn empty_message_falls_back_to_the_status() {
    match McpError::from(Rejection::new(RejectionKind::Forbidden, "")) {
        McpError::Forbidden(m) => assert_eq!(m, "request rejected with status 403"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn unlisted_statuses_keep_their_classification() {
    // `from_status` classifies a 418 as `BadRequest` while keeping the
    // status: the kind drives the projection.
    assert!(matches!(
        McpError::from(Rejection::from_status(StatusCode::IM_A_TEAPOT, "tea")),
        McpError::InvalidParams(_)
    ));
    assert!(matches!(
        McpError::from(Rejection::from_status(StatusCode::BAD_GATEWAY, "up")),
        McpError::Internal(_)
    ));
}

#[test]
fn the_kind_wins_over_a_remapped_status() {
    // An envelope may answer a kind with another status (a 403 hidden as a
    // 404, a timeout as a 408): MCP still projects the kind.
    let remapped = |kind, status| McpError::from(Rejection::with_status(kind, status, "boom"));
    assert!(matches!(
        remapped(RejectionKind::Unauthenticated, StatusCode::FORBIDDEN),
        McpError::Unauthorized(m) if m == "boom"
    ));
    assert!(matches!(
        remapped(RejectionKind::Forbidden, StatusCode::NOT_FOUND),
        McpError::Forbidden(m) if m == "boom"
    ));
    assert!(matches!(
        remapped(RejectionKind::NotFound, StatusCode::GONE),
        McpError::NotFound(m) if m == "boom"
    ));
    for kind in [
        RejectionKind::Internal,
        RejectionKind::Unavailable,
        RejectionKind::Timeout,
    ] {
        assert!(
            matches!(
                remapped(kind, StatusCode::REQUEST_TIMEOUT),
                McpError::Internal(ref m) if m == "boom"
            ),
            "{kind:?}"
        );
    }
}

/// The status fallback: an `Opaque` rejection and an `HttpError::Custom`
/// are only known by their status.
fn by_status(status: StatusCode) -> [McpError; 2] {
    [
        McpError::from(Rejection::with_status(RejectionKind::Opaque, status, "m")),
        McpError::from(HttpError::Custom {
            status,
            body: json!({ "error": "m" }),
        }),
    ]
}

#[test]
fn an_opaque_status_maps_like_an_http_error() {
    for error in by_status(StatusCode::UNAUTHORIZED) {
        assert!(matches!(error, McpError::Unauthorized(ref m) if m == "m"), "{error:?}");
    }
    for error in by_status(StatusCode::FORBIDDEN) {
        assert!(matches!(error, McpError::Forbidden(ref m) if m == "m"), "{error:?}");
    }
    for error in by_status(StatusCode::NOT_FOUND) {
        assert!(matches!(error, McpError::NotFound(ref m) if m == "m"), "{error:?}");
    }
    for status in [StatusCode::BAD_REQUEST, StatusCode::UNPROCESSABLE_ENTITY] {
        for error in by_status(status) {
            assert!(matches!(error, McpError::InvalidParams(ref m) if m == "m"), "{error:?}");
        }
    }
    for status in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::SERVICE_UNAVAILABLE] {
        for error in by_status(status) {
            assert!(matches!(error, McpError::Internal(ref m) if m == "m"), "{error:?}");
        }
    }
    for error in by_status(StatusCode::IM_A_TEAPOT) {
        assert!(matches!(error, McpError::Tool { ref message, .. } if message == "m"), "{error:?}");
    }
}

#[test]
fn named_http_errors_keep_their_message() {
    assert!(matches!(
        McpError::from(HttpError::not_found("gone")),
        McpError::NotFound(m) if m == "gone"
    ));
    assert!(matches!(
        McpError::from(HttpError::unauthorized("who")),
        McpError::Unauthorized(m) if m == "who"
    ));
    assert!(matches!(
        McpError::from(HttpError::forbidden("no")),
        McpError::Forbidden(m) if m == "no"
    ));
    assert!(matches!(
        McpError::from(HttpError::bad_request("bad")),
        McpError::InvalidParams(m) if m == "bad"
    ));
    assert!(matches!(
        McpError::from(HttpError::internal("oops")),
        McpError::Internal(m) if m == "oops"
    ));
}
