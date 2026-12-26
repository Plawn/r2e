//! Bean graph: the registration traits, the resolved [`BeanContext`], and the
//! [`BeanRegistry`] that validates and resolves the dependency graph.
//!
//! The module is split by responsibility — the public surface is unchanged and
//! is re-exported here:
//!
//! - [`traits`] — [`Bean`], [`AsyncBean`], [`Producer`], [`PostConstruct`],
//!   [`PreDestroy`], [`OnStart`], [`Registrable`].
//! - [`context`] — [`BeanContext`], the resolved read-only container.
//! - [`error`] — [`BeanError`].
//! - [`registry`] — the [`BeanRegistry`] struct, its registration records and
//!   the internal hook type aliases.
//! - [`registry_provide`] / [`plugin_nodes`] — the registration entry points
//!   (`provide`/`register`/`register_producer`, plugin group + projection nodes).
//! - [`graph`] — deduplication, validation and topological sorting.
//! - [`resolve`] — graph resolution and bean construction.
//! - [`reuse`] — dev-reload fingerprinting and the [`ReusePlan`].

mod config_load;
mod context;
mod error;
pub mod event_subscriber;
mod graph;
pub mod graph_handle;
pub mod late;
pub mod lazy;
mod registry;
mod registry_provide;
mod resolve;
mod reuse;
pub mod scheduled_source;
pub mod service;
mod traits;

pub use config_load::LoadableConfig;
pub use context::{BeanContext, BuildHList};
pub use error::{BeanError, BootError};
pub use graph_handle::GraphHandle;
pub use registry::BeanRegistry;
pub use reuse::ReusePlan;
#[cfg(feature = "dev-reload")]
pub use traits::BeanFingerprints;
pub use traits::{
    AsyncBean, AsyncShutdownHook, Bean, BeanDecoFill, LifecycleFuture, OnStart, OnStartHook,
    PostConstruct, PreDestroy, Producer, Registrable,
};

pub(crate) use registry::{
    BeanRegistration, EventSubscriberHook, OnStartSourceHook, ScheduledSourceHook,
    ServiceSourceHook,
};
pub(crate) use reuse::reuse_clone_none;

use registry::{Factory, LazyBeanRegistration, PostConstructFn, RegMeta, ServiceConfigDecl};
use reuse::{reuse_clone_of, ReuseCloneFn};
