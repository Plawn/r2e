//! Re-export of the HTTP tracing layer from [`crate::builtins::http_trace::layer`].
//!
//! Kept at `crate::runtime::http_trace` for path compatibility while the layer
//! lives next to its [`HttpTrace`](crate::builtins::http_trace::HttpTrace) plugin.

pub use crate::builtins::http_trace::layer::*;
