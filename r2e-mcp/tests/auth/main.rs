//! Auth subsystem tests: OAuth 2.1 resource-server layer, well-knowns, DCR
//! shim, discovery, scope policy and per-tool authorization.

#[path = "../support/mod.rs"]
mod support;

mod fixtures;

mod backends;
mod basic;
mod clients;
mod completion;
mod config;
mod discovery;
mod endpoint;
mod identity;
mod keycloak;
mod layer;
mod observability;
mod pagination;
mod registry;
mod rest;
mod scopes;
mod sessions;
mod shim;
mod tools;
mod wellknown;

#[cfg(feature = "testing")]
mod pin;
