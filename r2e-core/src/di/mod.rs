//! Container-adjacent building blocks: lazy/late beans, feature modules,
//! bean-generated transverse traits, and the metadata registry.

pub mod bundle;
pub use crate::beans::event_subscriber;
pub use crate::beans::late;
pub use crate::beans::lazy;
pub use crate::meta;
pub mod module;
pub use crate::beans::scheduled_source;
