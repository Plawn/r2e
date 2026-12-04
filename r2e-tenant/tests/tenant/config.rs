//! `TenancyConfig` accessors: every absent key falls back to its documented
//! default, `0` switches a duration off, and set values pass through.

use std::time::Duration;

use r2e_tenant::config::{
    DEFAULT_CREATE_TIMEOUT, DEFAULT_IDLE_TTL, DEFAULT_MAX_NEGATIVE, DEFAULT_NEGATIVE_TTL,
};
use r2e_tenant::TenancyConfig;

#[test]
fn the_built_in_defaults_are_the_documented_values() {
    // The docs promise 15m / 10s / 5s / 1024; the constants are what the
    // accessors fall back to, so pin the numbers rather than the names.
    assert_eq!(DEFAULT_IDLE_TTL, Duration::from_secs(900));
    assert_eq!(DEFAULT_CREATE_TIMEOUT, Duration::from_secs(10));
    assert_eq!(DEFAULT_NEGATIVE_TTL, Duration::from_secs(5));
    assert_eq!(DEFAULT_MAX_NEGATIVE, 1024);
}

#[test]
fn an_empty_section_uses_the_defaults() {
    let config = TenancyConfig::default();
    assert!(config.is_enabled(), "tenancy is on unless switched off");
    assert_eq!(config.idle_ttl(), Some(DEFAULT_IDLE_TTL));
    assert_eq!(config.create_timeout(), Some(DEFAULT_CREATE_TIMEOUT));
    assert_eq!(config.negative_ttl(), Some(DEFAULT_NEGATIVE_TTL));
    assert_eq!(config.max_negative(), DEFAULT_MAX_NEGATIVE);
}

#[test]
fn set_values_pass_through() {
    let config = TenancyConfig {
        enabled: Some(false),
        negative_ttl: Some(Duration::from_millis(1500)),
        max_negative: Some(7),
        ..Default::default()
    };
    assert!(!config.is_enabled());
    assert_eq!(config.negative_ttl(), Some(Duration::from_millis(1500)));
    assert_eq!(config.max_negative(), 7);

    let on = TenancyConfig {
        enabled: Some(true),
        ..Default::default()
    };
    assert!(on.is_enabled());
}

#[test]
fn a_zero_negative_ttl_disables_negative_caching() {
    let config = TenancyConfig {
        negative_ttl: Some(Duration::ZERO),
        ..Default::default()
    };
    assert_eq!(config.negative_ttl(), None);
}
