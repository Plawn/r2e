//! Tests for `r2e_openfga::config` and the `tonic::Status` → `OpenFgaError`
//! mapping in `r2e_openfga::error`.

use r2e_openfga::{OpenFgaConfig, OpenFgaError};

#[test]
fn deserialized_config_fills_documented_defaults() {
    let cfg: OpenFgaConfig = r2e_core::json::from_str(
        r#"{"endpoint": "http://localhost:8080", "store_id": "store"}"#,
    )
    .expect("minimal config deserializes");
    assert_eq!(cfg.connect_timeout_secs, 10);
    assert_eq!(cfg.request_timeout_secs, 5);
    assert!(cfg.cache_enabled);
    assert_eq!(cfg.cache_ttl_secs, 60);
    assert!(cfg.model_id.is_none());
    assert!(cfg.api_token.is_none());
}

#[test]
fn validate_rejects_empty_endpoint_and_store_id() {
    assert!(OpenFgaConfig::new("http://localhost:8080", "store")
        .validate()
        .is_ok());
    assert!(matches!(
        OpenFgaConfig::new("", "store").validate(),
        Err(OpenFgaError::InvalidConfig(msg)) if msg.contains("endpoint")
    ));
    assert!(matches!(
        OpenFgaConfig::new("http://localhost:8080", "").validate(),
        Err(OpenFgaError::InvalidConfig(msg)) if msg.contains("store_id")
    ));
}

#[test]
fn deadline_exceeded_status_maps_to_timeout() {
    let err: OpenFgaError = r2e_openfga::tonic::Status::deadline_exceeded("slow").into();
    assert!(matches!(err, OpenFgaError::Timeout), "{err:?}");

    let err: OpenFgaError = r2e_openfga::tonic::Status::internal("boom").into();
    assert!(
        matches!(&err, OpenFgaError::ServerError(msg) if msg == "boom"),
        "{err:?}"
    );
}
