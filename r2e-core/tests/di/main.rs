//! Dependency injection: the bean graph and everything that shapes it —
//! resolution order, async beans, producers, optional/lazy beans, defaults vs.
//! alternatives, pinned overrides, lifecycle hooks, and feature modules.

#[path = "../support/mod.rs"]
mod support;

mod async_beans;
mod context;
mod defaults;
mod fallible;
#[cfg(feature = "dev-reload")]
mod fingerprint;
mod fixtures;
mod graph;
mod hooks;
mod lazy_bean;
mod lazy_cell;
mod lifecycle;
mod live_config;
mod module;
mod module_prefix;
mod module_shared_core;
mod option_config;
mod option_type;
mod optional;
mod pinned;
mod prestate_controller;
mod producer_attrs;
mod producers;
