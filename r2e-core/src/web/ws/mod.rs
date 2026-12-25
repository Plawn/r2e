//! WebSocket utilities — ergonomic wrappers, handler trait, and broadcaster.
//!
//! # WsStream
//!
//! An ergonomic wrapper around the underlying [`WebSocket`](crate::http::ws::WebSocket)
//! with typed helpers for text, JSON, and binary messages.
//!
//! `send*` methods write **and flush** one frame at a time. For bulk transport,
//! the explicit batching API (`feed*` + `flush`) lets a caller queue several
//! frames and hand them to the socket in a single write — see
//! [`WsStream::feed`].
//!
//! # WsHandler
//!
//! An optional lifecycle trait for structured WebSocket handling. The framework
//! manages the message loop; you implement `on_connect`, `on_message`, `on_close`.
//!
//! # WsBroadcaster / WsRooms
//!
//! Multi-client broadcast utilities for chat rooms, notifications, etc.
//!
//! # Shutdown
//!
//! Sessions opened by a generated `#[ws(...)]` route are **tracked**: they run
//! on the app's tracked-handle lane ([`WsSessions`](crate::builder::WsSessions))
//! instead of axum's detached upgrade task, they own the bean graph while they
//! run, and shutdown joins them under `shutdown_grace_period`. A
//! [`WsStream`] built that way also watches the shutdown token and ends its
//! receive loop with a [`CLOSE_GOING_AWAY`] frame. See
//! `docs/features/22-serve-lifecycle.md`.

mod broadcaster;
mod split;
mod stream;

pub use broadcaster::{WsBroadcastReceiver, WsBroadcaster, WsRooms};
pub use split::{WsReader, WsWriter};
pub use stream::{
    run_ws_handler, MessageTooBig, WsError, WsHandler, WsStream, CLOSE_GOING_AWAY,
    CLOSE_HANDSHAKE_TIMEOUT, CLOSE_MESSAGE_TOO_BIG, SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT,
};

// ── Subprotocols ─────────────────────────────────────────────────────────

/// The subprotocols a client offered in `Sec-WebSocket-Protocol`, in order.
///
/// Reads the request headers, so it works **before** the upgrade — in a
/// [`Guard`](crate::Guard) or [`PreAuthGuard`](crate::PreAuthGuard), through
/// `ctx.headers`. That is where a browser client can carry a credential: the
/// WebSocket API lets a page set no other request header.
///
/// Every header line is split on commas and trimmed; empty entries and
/// non-visible-ASCII lines are skipped. The values are arbitrary client text.
///
/// ```ignore
/// let ticket = requested_protocols(ctx.headers)
///     .find_map(|p| p.strip_prefix("app.ticket."));
/// ```
pub fn requested_protocols(headers: &crate::http::HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(crate::http::header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .filter(|protocol| !protocol.is_empty())
}

/// Frame limit a session keeps when `#[ws]` sets only `max_message_size`
/// (the transport default, 16 MiB).
const DEFAULT_MAX_FRAME_SIZE: usize = 16 << 20;

/// Apply the `#[ws(max_message_size = .., max_frame_size = ..)]` limits to an
/// upgrade. Called by the generated handler; not a public API.
///
/// The frame limit is clamped to the message limit: a frame is refused on its
/// header, before its payload is read, whereas the message limit alone is only
/// checked once a frame has been buffered. Clamping makes an oversized message
/// close the connection without ever being held in memory in full.
#[doc(hidden)]
pub fn __limit_upgrade(
    upgrade: crate::http::ws::WebSocketUpgrade,
    max_message_size: Option<usize>,
    max_frame_size: Option<usize>,
) -> crate::http::ws::WebSocketUpgrade {
    let Some(message) = max_message_size else {
        return match max_frame_size {
            Some(frame) => upgrade.max_frame_size(frame),
            None => upgrade,
        };
    };
    let frame = max_frame_size.unwrap_or(DEFAULT_MAX_FRAME_SIZE).min(message);
    upgrade.max_message_size(message).max_frame_size(frame)
}

/// Judge the outcome of the `WebSocketUpgrade` extraction, which a generated
/// `#[ws]` handler runs FIRST, before pre-auth guards, identity, guards and
/// params (#1526). Called by the generated handler; not a public API.
///
/// - `Err(rejection)`: the client's handshake is wrong (method, `Connection`,
///   `Upgrade`, `Sec-WebSocket-Key`, `Sec-WebSocket-Version`) — refuse now,
///   before anything with a side effect (a single-use ticket consumed by an
///   identity extractor, a rate-limit token) runs for a request that can never
///   open a socket.
/// - `Ok(Err(rejection))`: the handshake is well-formed but the connection
///   carries no upgrade state (`426`, an in-process request with no hyper
///   connection behind it). That is not the client's fault, so it is
///   **deferred**: the handler runs the pipeline and only then refuses, which
///   keeps guard and identity refusals observable in-process (`TestApp`).
/// - `Ok(Ok(upgrade))`: go.
#[doc(hidden)]
#[allow(clippy::type_complexity)]
pub fn __judge_handshake(
    extracted: Result<crate::http::ws::WebSocketUpgrade, crate::http::ws::WebSocketUpgradeRejection>,
) -> Result<Result<crate::http::ws::WebSocketUpgrade, crate::Rejection>, crate::Rejection> {
    use crate::http::ws::WebSocketUpgradeRejection;
    match extracted {
        Ok(upgrade) => Ok(Ok(upgrade)),
        Err(rejection @ WebSocketUpgradeRejection::ConnectionNotUpgradable(_)) => {
            Ok(Err(crate::Rejection::from(rejection)))
        }
        Err(rejection) => Err(crate::Rejection::from(rejection)),
    }
}

