//! HTTP surface: extractors, response types, error mapping, the streaming
//! primitives (SSE/WebSocket), the managed-resource lifecycle, and the
//! built-in HTTP plugins.

#[path = "../support/mod.rs"]
mod support;

mod fixtures;

mod api_error;
mod error;
mod extract;
mod fallback;
mod health;
mod http_trace;
mod json;
mod layer_slots;
mod managed;
#[cfg(feature = "multipart")]
mod multipart;
mod pagination;
mod panic;
mod params;
mod plugins;
mod projection;
mod rejection;
mod request_id;
mod secure_headers;
mod sse;
#[cfg(feature = "ws")]
mod ws;
