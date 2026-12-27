//! Configuration: `R2eConfig`, the `ConfigProperties` derive and its sections,
//! `FromConfigValue`, environment overlays, secret resolution, file loading,
//! and startup validation.

#[path = "../support/mod.rs"]
mod support;

mod core;
mod de;
mod env;
mod errors;
mod layered;
mod live_config;
mod loader;
mod properties;
mod provider;
mod registry;
mod report;
mod secret_providers;
mod secrets;
mod sections;
mod serde_config;
mod tree;
mod validation;
mod value;
