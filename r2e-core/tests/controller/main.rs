//! Controllers: the per-request façade over an application-scoped core,
//! the core-only path (`#[anonymous]`, consumers, scheduled), injection
//! scopes, and catch-all / proxy routing.

#[path = "../support/mod.rs"]
mod support;

mod anonymous;
mod attrs;
mod config;
mod core_path;
mod error_meta;
mod facade;
mod fixtures;
mod identity_reuse;
mod layers;
mod lifecycle;
mod live_config;
mod peer_addr;
mod proxy_routes;
mod route_meta;
mod schema_contracts;
mod scope;
mod streaming_meta;
mod tuple;
