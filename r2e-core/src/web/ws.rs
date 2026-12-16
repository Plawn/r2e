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

use std::borrow::Borrow;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::http::ws::{CloseFrame, Message, WebSocket};
use crate::rt::sync::broadcast;
use crate::rt::CancelToken;
use dashmap::DashMap;
use futures_util::{Sink, SinkExt, Stream};
use serde::{de::DeserializeOwned, Serialize};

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

// ── WsError ──────────────────────────────────────────────────────────────

/// Errors from WebSocket operations.
#[derive(Debug)]
pub enum WsError {
    Send(crate::http::Error),
    Recv(crate::http::Error),
    Json(crate::json::JsonError),
    Closed,
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::Send(e) => write!(f, "ws send: {e}"),
            WsError::Recv(e) => write!(f, "ws recv: {e}"),
            WsError::Json(e) => write!(f, "ws json: {e}"),
            WsError::Closed => write!(f, "ws closed"),
        }
    }
}

impl std::error::Error for WsError {}

// ── WsStream ─────────────────────────────────────────────────────────────

/// Ergonomic wrapper around the underlying WebSocket with typed helpers.
///
/// # Sending: `send*` vs `feed*` + `flush`
///
/// Every `send*` method (`send`, `send_text`, `send_json`, `send_binary`)
/// queues **one** frame and flushes it to the socket immediately — the message
/// is on the wire when the future resolves. That is the right default for
/// request/response style traffic.
///
/// For bulk transport (proxies, file streaming, fan-out of many small frames)
/// use the explicit batching API instead: [`feed`](Self::feed) /
/// [`feed_text`](Self::feed_text) / [`feed_binary`](Self::feed_binary) queue a
/// frame **without** flushing, and one [`flush`](Self::flush) pushes everything
/// queued so far in a single write. Fewer syscalls, fewer wakeups, same frame
/// order. There is no timer and no background writer: nothing leaves the
/// process until you call `flush` (or a `send*`, which flushes too).
///
/// ```ignore
/// for message in batch {
///     ws.feed(message).await?;
/// }
/// ws.flush().await?;
/// ```
///
/// `feed*` still awaits the sink's readiness before queueing, so backpressure
/// from the transport is honoured. The framework does **not** cap what you
/// queue between flushes — the caller must bound the batch (number of frames
/// and total bytes, e.g. 16 frames / 256 KiB) to keep memory and latency in
/// check.
///
/// `WsStream` also implements [`futures_util::Sink<Message>`], so it composes
/// with `SinkExt` combinators (`send_all`, `forward`, …).
///
/// # Closing
///
/// End a session with [`close`](Self::close) or
/// [`close_with`](Self::close_with) (a code and a reason). Both run the
/// RFC 6455 closing handshake: once the close frame is written they keep
/// reading — and discarding — what the peer sends until its own close frame
/// arrives, for at most [`CLOSE_HANDSHAKE_TIMEOUT`]. Dropping a socket that
/// still has unread inbound bytes makes the kernel reset the connection, and a
/// reset can discard what was on its way to the peer, the close frame
/// included: a peer that was still writing would see `connection reset`
/// instead of the code and the reason.
///
/// The same handshake follows the [`CLOSE_GOING_AWAY`] frame the stream
/// writes on an app shutdown.
///
/// When the peer closes first, [`next`](Self::next) writes the answer the
/// socket queued before yielding the close frame, so a loop may stop on it
/// and drop the stream, as [`on_each`](Self::on_each),
/// [`next_text`](Self::next_text), [`next_json`](Self::next_json) and
/// [`run_ws_handler`] do. That write, like the one of the
/// [`CLOSE_MESSAGE_TOO_BIG`] frame answering an oversized message, is
/// bounded by the same budget.
///
/// Not covered: a close frame written by hand
/// (`send(Message::Close(..))`), the [`Sink`] implementation's `close`
/// (`SinkExt::close`), and anything done on the socket after
/// [`into_inner`](Self::into_inner). Prefer `close_with`.
///
/// # Reading and writing concurrently
///
/// [`split`](Self::split) gives a [`WsWriter`] and a [`WsReader`] that keep
/// the closing handshake, the shutdown behaviour below and the size limits.
///
/// # Shutdown
///
/// A stream built by a generated `#[ws(...)]` route watches the app shutdown
/// token. When graceful shutdown starts, the **next**
/// [`next`](Self::next)/[`next_text`](Self::next_text)/[`next_json`](Self::next_json)/[`on_each`](Self::on_each)
/// call sends a `1001 Going Away` close frame, waits up to
/// [`SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`] for the peer's own close frame, and
/// then reports end-of-stream (`None`) — so the usual `while let Some(msg) = ws.next().await` loop ends by
/// itself, in time to run whatever comes after it. A loop that never awaits the
/// receive side (a pure broadcast pusher, say) must observe
/// [`shutdown_requested`](Self::shutdown_requested) itself, or it will be
/// abandoned once `shutdown_grace_period` elapses — with a warning naming
/// `ws:<Controller>::<method>`. See `docs/features/22-serve-lifecycle.md`.
pub struct WsStream {
    inner: WebSocket,
    /// The reason written in the [`CLOSE_MESSAGE_TOO_BIG`] frame, when the
    /// session chose one ([`set_too_big_reason`](Self::set_too_big_reason)).
    too_big_reason: Option<TooBigReason>,
    /// The app shutdown token, when this stream belongs to a serving app.
    /// `None` for a hand-built stream ([`new`](Self::new)) and for a session in
    /// an app that is not served through `run()` (`TestApp`), which is exactly
    /// the "no shutdown to observe" case.
    shutdown: Option<CancelToken>,
    /// Set once the stream has written a close frame of its own and run the
    /// closing handshake, so every later receive reports end-of-stream instead
    /// of reading a socket whose inbound side was already drained.
    closed: bool,
    /// What `next` read and still owes its caller: parked here before the
    /// wait for the answer to be written, so a call cancelled in that wait
    /// loses nothing.
    pending: Option<Result<Message, WsError>>,
}

/// WebSocket close code sent to live sessions when the app shuts down: RFC 6455
/// `1001 Going Away`, "the server is going down".
pub const CLOSE_GOING_AWAY: u16 = 1001;

/// WebSocket close code sent when the peer's message or frame exceeds the
/// route's `max_message_size` / `max_frame_size`: RFC 6455 `1009 Message Too
/// Big`.
pub const CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

/// The closing-handshake budget of [`WsStream::close`] /
/// [`WsStream::close_with`] (and their [`WsWriter`] counterparts), covering
/// both the write of the close frame and the wait for the peer's own,
/// discarding whatever else it sends.
///
/// A bound, not a delay: a peer that answers ends the wait at once. A peer
/// that never reads — and so never answers — costs the full second.
pub const CLOSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);

/// The closing-handshake budget on the app-shutdown path, covering both the
/// write of the [`CLOSE_GOING_AWAY`] frame and the wait for the peer's answer.
///
/// Shorter than [`CLOSE_HANDSHAKE_TIMEOUT`] so that a crowd of slow or silent
/// peers cannot eat into `shutdown_grace_period`.
pub const SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(150);

/// The most bytes a close frame's reason can carry: a control frame's payload
/// is at most 125 bytes (RFC 6455 §5.5), 2 of which are the status code.
const MAX_CLOSE_REASON_BYTES: usize = 123;

/// `reason` cut to [`MAX_CLOSE_REASON_BYTES`], on a UTF-8 boundary.
fn bound_close_reason(mut reason: String) -> String {
    if reason.len() > MAX_CLOSE_REASON_BYTES {
        let mut end = MAX_CLOSE_REASON_BYTES;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
    }
    reason
}

pub use crate::http::ws::MessageTooBig;

/// The session's own wording for the [`CLOSE_MESSAGE_TOO_BIG`] close frame.
type TooBigReason = Box<dyn FnOnce(MessageTooBig) -> String + Send>;

/// The reason of the [`CLOSE_MESSAGE_TOO_BIG`] frame answering `error`: the
/// session's wording when it set one and the sizes are known, the fixed
/// `"message too big"` otherwise. Bounded like any close reason.
fn too_big_close_reason(hook: Option<TooBigReason>, error: &crate::http::Error) -> String {
    match (hook, crate::http::ws::message_too_big(error)) {
        (Some(hook), Some(sizes)) => bound_close_reason(hook(sizes)),
        _ => "message too big".to_owned(),
    }
}

impl crate::http::ws::IsWebSocket for WsStream {}

impl WsStream {
    /// Wrap a raw Axum WebSocket.
    ///
    /// The stream observes no shutdown token — use
    /// [`with_shutdown`](Self::with_shutdown) for a session that should end on
    /// its own when the app shuts down. Generated `#[ws]` routes do that for
    /// you.
    pub fn new(socket: WebSocket) -> Self {
        Self {
            inner: socket,
            too_big_reason: None,
            shutdown: None,
            closed: false,
            pending: None,
        }
    }

    /// Wrap a raw Axum WebSocket that ends itself when `shutdown` fires.
    ///
    /// Called by generated `#[ws(...)]` code with the app shutdown token
    /// (`None` when the app is not served through `run()`). See the
    /// [type docs](Self#shutdown) for what the session then observes.
    pub fn with_shutdown(socket: WebSocket, shutdown: Option<CancelToken>) -> Self {
        Self {
            inner: socket,
            too_big_reason: None,
            shutdown,
            closed: false,
            pending: None,
        }
    }

    /// The subprotocol negotiated for this session, if any.
    ///
    /// `Some` when the route declares `#[ws("/path", protocols = [..])]` and
    /// the client offered one of them in `Sec-WebSocket-Protocol`: the value is
    /// the one echoed back in the upgrade response (the route's most preferred
    /// match). `None` when the route declares no protocols, or when the client
    /// offered none of them — the upgrade is not refused in that case, so a
    /// session that requires a subprotocol should close here (browsers fail the
    /// connection on their side when they asked for one and got none).
    pub fn protocol(&self) -> Option<&str> {
        self.inner.protocol().and_then(|value| value.to_str().ok())
    }

    /// Choose the reason of the [`CLOSE_MESSAGE_TOO_BIG`] (`1009`) close frame
    /// this stream writes when the peer sends a message or a frame over the
    /// route's `max_message_size` / `max_frame_size`.
    ///
    /// Without it the reason is the fixed `"message too big"`. `reason` is
    /// called at most once, when the oversized message arrives, with the size
    /// that broke the bound and the bound itself ([`MessageTooBig`]). What it
    /// returns is bounded like any close reason: truncated to 123 bytes on a
    /// UTF-8 character boundary (see [`close_with`](Self::close_with)).
    /// Calling this again replaces the previous wording.
    ///
    /// ```ignore
    /// ws.set_too_big_reason(|m| format!("message of {} bytes over the {} allowed", m.size, m.limit));
    /// ```
    pub fn set_too_big_reason<F>(&mut self, reason: F)
    where
        F: FnOnce(MessageTooBig) -> String + Send + 'static,
    {
        self.too_big_reason = Some(Box::new(reason));
    }

    /// The app shutdown token this session observes, if any.
    pub fn shutdown_token(&self) -> Option<&CancelToken> {
        self.shutdown.as_ref()
    }

    /// Resolves when the app starts shutting down.
    ///
    /// For loops that do not sit on the receive side — `rt::select!` this
    /// against your own work and end the session when it wins. Pending forever
    /// when there is no token (a hand-built stream, or a `TestApp` that never
    /// shuts down), so it is safe to select on unconditionally.
    ///
    /// The returned future borrows nothing: `WsStream` is `Send` but not
    /// `Sync`, so a future holding `&self` across an await would make the whole
    /// session future non-`Send` — and a session must be `Send` to be spawned
    /// and tracked.
    pub fn shutdown_requested(
        &self,
    ) -> impl std::future::Future<Output = ()> + Send + 'static + use<> {
        let token = self.shutdown.clone();
        async move {
            match token {
                Some(token) => token.cancelled_owned().await,
                None => std::future::pending::<()>().await,
            }
        }
    }

    // ── Send (queue + flush) ──

    /// Send a raw message: queue it and flush the socket.
    ///
    /// The frame is on the wire when this resolves. Equivalent to
    /// [`feed`](Self::feed) followed by [`flush`](Self::flush).
    pub async fn send(&mut self, msg: Message) -> Result<(), WsError> {
        self.inner.send(msg).await.map_err(WsError::Send)
    }

    /// Send a text message.
    pub async fn send_text(&mut self, text: impl Into<String>) -> Result<(), WsError> {
        self.send(Message::Text(text.into().into())).await
    }

    /// Send a JSON-serialized message.
    pub async fn send_json<T: Serialize>(&mut self, data: &T) -> Result<(), WsError> {
        let json = crate::json::to_string(data).map_err(WsError::Json)?;
        self.send_text(json).await
    }

    /// Send a binary message.
    pub async fn send_binary(&mut self, data: impl Into<bytes::Bytes>) -> Result<(), WsError> {
        self.send(Message::Binary(data.into())).await
    }

    // ── Batching (queue without flush) ──

    /// Queue a raw message **without** flushing.
    ///
    /// Waits for the sink to be ready (backpressure), then enqueues the frame.
    /// Nothing is written to the socket until [`flush`](Self::flush) — or any
    /// `send*` call, which flushes as part of its contract. Frames are
    /// delivered in `feed` order.
    ///
    /// Bound the batch yourself: there is no built-in cap on queued frames or
    /// bytes between flushes.
    ///
    /// ```ignore
    /// for message in batch {
    ///     ws.feed(message).await?;
    /// }
    /// ws.flush().await?;
    /// ```
    pub async fn feed(&mut self, msg: Message) -> Result<(), WsError> {
        self.inner.feed(msg).await.map_err(WsError::Send)
    }

    /// Queue a text message without flushing. See [`feed`](Self::feed).
    pub async fn feed_text(&mut self, text: impl Into<String>) -> Result<(), WsError> {
        self.feed(Message::Text(text.into().into())).await
    }

    /// Queue a binary message without flushing. See [`feed`](Self::feed).
    ///
    /// The payload is moved into the frame as [`bytes::Bytes`] — no copy.
    pub async fn feed_binary(&mut self, data: impl Into<bytes::Bytes>) -> Result<(), WsError> {
        self.feed(Message::Binary(data.into())).await
    }

    /// Flush every queued frame to the socket.
    ///
    /// Valid with nothing queued (no-op). Resolves once the transport has
    /// accepted all pending frames.
    pub async fn flush(&mut self) -> Result<(), WsError> {
        self.inner.flush().await.map_err(WsError::Send)
    }

    /// Flush queued frames, send a close frame carrying no status code, and
    /// run the closing handshake.
    ///
    /// Further `send*`/`feed*` calls fail and every later receive reports
    /// end-of-stream. Resolves once the peer's close frame has arrived or the
    /// budget has run out — see the [type docs](Self#closing). Use
    /// [`close_with`](Self::close_with) to tell the peer why.
    ///
    /// One budget covers writing the close frame and waiting for the answer:
    /// [`CLOSE_HANDSHAKE_TIMEOUT`], cut down to
    /// [`SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`] from the moment the app starts
    /// shutting down. `Ok(())` means the frame was written, answered or not.
    /// Fails with [`WsError::Closed`] when the frame could not be written
    /// within the budget (a peer that stopped reading), and with
    /// [`WsError::Send`] when the write itself failed; the session counts as
    /// closed either way.
    pub async fn close(&mut self) -> Result<(), WsError> {
        self.closed = true;
        let inner = &mut self.inner;
        let written = AtomicBool::new(false);
        bounded_close_handshake(&self.shutdown, &written, async {
            SinkExt::close(&mut *inner).await.map_err(WsError::Send)?;
            written.store(true, Ordering::Release);
            drain(inner).await;
            Ok(())
        })
        .await
    }

    /// Flush queued frames, send a close frame with `code` and `reason`, and
    /// run the closing handshake.
    ///
    /// `code` is an RFC 6455 status code — `1000` for a normal closure,
    /// `4000..=4999` for application-defined ones. The reason travels in a
    /// control frame, which holds at most 123 bytes of it: a longer reason is
    /// **truncated** to its first 123 bytes, cut back to a UTF-8 character
    /// boundary (so it may come out a few bytes shorter), rather than making
    /// the frame unsendable. Otherwise identical to [`close`](Self::close).
    ///
    /// ```ignore
    /// ws.close_with(4001, "ticket expired").await?;
    /// ```
    pub async fn close_with(
        &mut self,
        code: u16,
        reason: impl Into<String>,
    ) -> Result<(), WsError> {
        let frame = CloseFrame {
            code,
            reason: bound_close_reason(reason.into()).into(),
        };
        self.closed = true;
        let inner = &mut self.inner;
        let written = AtomicBool::new(false);
        bounded_close_handshake(&self.shutdown, &written, async {
            SinkExt::send(&mut *inner, Message::Close(Some(frame)))
                .await
                .map_err(WsError::Send)?;
            written.store(true, Ordering::Release);
            drain(inner).await;
            Ok(())
        })
        .await
    }

    // ── Receive ──

    /// Receive the next message, or `None` if the connection is closed **or the
    /// app is shutting down**.
    ///
    /// On the first poll after the shutdown token fires, this sends a
    /// [`CLOSE_GOING_AWAY`] frame and reports end-of-stream; every later call
    /// returns `None` immediately. Nothing is lost that would not be lost
    /// anyway: the alternative is the session being killed outright when the
    /// runtime goes down. See the [type docs](Self#shutdown).
    ///
    /// A message or frame over the route's `max_message_size` /
    /// `max_frame_size` is reported as `Some(Err(WsError::Recv(_)))`, after a
    /// [`CLOSE_MESSAGE_TOO_BIG`] close frame has been written; the stream is
    /// over from then on. The frame's reason is `"message too big"` unless
    /// [`set_too_big_reason`](Self::set_too_big_reason) chose another.
    ///
    /// On a close frame from the peer, the answer the socket queued is
    /// written before the frame is yielded, and the next call reports `None`.
    /// See the [type docs](Self#closing).
    ///
    /// Both writes are bounded by [`CLOSE_HANDSHAKE_TIMEOUT`], cut at
    /// shutdown. Cancel-safe for what it yields: a call dropped during that
    /// wait loses neither the close frame nor the receive error — the next
    /// call yields it at once — but may leave the answer unwritten.
    pub async fn next(&mut self) -> Option<Result<Message, WsError>> {
        if self.pending.is_some() {
            return self.pending.take();
        }
        let received = self.receive().await;
        let refusal = match &received {
            Some(Err(WsError::Recv(error))) if crate::http::ws::is_message_too_big(error) => {
                Some(CloseFrame {
                    code: CLOSE_MESSAGE_TOO_BIG,
                    reason: too_big_close_reason(self.too_big_reason.take(), error).into(),
                })
            }
            _ => None,
        };
        if refusal.is_none() && !matches!(received, Some(Ok(Message::Close(_)))) {
            return received;
        }
        // The session is over and the peer is owed a frame: our `1009`, or
        // the answer to its close, which the socket only queued. What was
        // read is parked first — a call cancelled in the wait still yields it.
        self.closed = true;
        self.pending = received;
        let inner = &mut self.inner;
        bounded_answer(&self.shutdown, async {
            match refusal {
                Some(frame) => SinkExt::send(inner, Message::Close(Some(frame))).await,
                None => SinkExt::flush(inner).await,
            }
        })
        .await;
        self.pending.take()
    }

    /// [`next`](Self::next) without the answer to an oversized message.
    async fn receive(&mut self) -> Option<Result<Message, WsError>> {
        use crate::rt::stream::StreamExt;
        if self.closed {
            return None;
        }
        // Clone the token out: `cancelled()` borrows `self.shutdown` while
        // `inner.next()` needs `&mut self.inner`.
        let Some(shutdown) = self.shutdown.clone() else {
            return self.inner.next().await.map(|r| r.map_err(WsError::Recv));
        };
        // `biased`: once shutdown has fired the session is over, so never let a
        // busy socket keep winning the race. Both arms are cancel-safe —
        // `StreamExt::next` on a `WebSocket` buffers nothing on drop.
        let received = crate::rt::select! {
            biased;
            _ = shutdown.cancelled() => None,
            msg = self.inner.next() => Some(msg),
        };
        match received {
            Some(msg) => msg.map(|r| r.map_err(WsError::Recv)),
            None => {
                self.begin_going_away().await;
                None
            }
        }
    }

    /// Send the going-away close frame, once, and run the closing handshake.
    /// Errors are swallowed: the peer may already be gone, and either way the
    /// session ends here.
    ///
    /// One budget covers the write and the wait: a peer that stopped reading
    /// must not hold the session — and the drain — until the grace period
    /// runs out.
    async fn begin_going_away(&mut self) {
        self.closed = true;
        let frame = CloseFrame {
            code: CLOSE_GOING_AWAY,
            reason: "server shutting down".into(),
        };
        let _ = crate::rt::timeout(SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT, async {
            if self.send(Message::Close(Some(frame))).await.is_ok() {
                drain(&mut self.inner).await;
            }
        })
        .await;
    }

    /// Receive the next text message, skipping non-text messages.
    pub async fn next_text(&mut self) -> Option<Result<String, WsError>> {
        loop {
            match self.next().await? {
                Ok(Message::Text(text)) => return Some(Ok(text.to_string())),
                Ok(Message::Close(_)) => return None,
                Err(e) => return Some(Err(e)),
                _ => continue,
            }
        }
    }

    /// Receive the next message and deserialize as JSON.
    ///
    /// Decodes directly from the text frame's backing bytes to avoid the
    /// intermediate `String` allocation of the naive `next_text` + `from_str` path.
    pub async fn next_json<T: DeserializeOwned>(&mut self) -> Option<Result<T, WsError>> {
        loop {
            match self.next().await? {
                Ok(Message::Text(bytes)) => {
                    return Some(crate::json::from_slice(bytes.as_bytes()).map_err(WsError::Json));
                }
                Ok(Message::Close(_)) => return None,
                Err(e) => return Some(Err(e)),
                _ => continue,
            }
        }
    }

    /// Process messages in a loop with a callback. Returns when the connection closes.
    pub async fn on_each<F, Fut>(&mut self, mut handler: F)
    where
        F: FnMut(Message) -> Fut,
        Fut: Future<Output = Option<Message>>,
    {
        while let Some(Ok(msg)) = self.next().await {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            if let Some(reply) = handler(msg).await
                && self.send(reply).await.is_err() {
                    break;
                }
        }
    }

    /// Unwrap into the raw Axum WebSocket (escape hatch).
    ///
    /// The raw socket observes no shutdown token and answers nothing on its
    /// own. To read and write concurrently while keeping what the stream
    /// enforces, use [`split`](Self::split) instead.
    pub fn into_inner(self) -> WebSocket {
        self.inner
    }

    /// Split the stream into a write half and a read half, to drive them from
    /// two tasks — a reader feeding a session, a writer draining a queue and
    /// sending pings.
    ///
    /// Unlike [`into_inner`](Self::into_inner) followed by a raw split, the
    /// halves keep everything the stream does on its own:
    ///
    /// - **Shutdown.** Both halves observe the stream's shutdown token. When
    ///   it fires, the session is closed with [`CLOSE_GOING_AWAY`] by
    ///   whichever half is used first: [`WsReader::next`] writes the frame,
    ///   runs the closing handshake and reports end-of-stream, exactly like
    ///   [`WsStream::next`]; a [`WsWriter`] call writes it and fails with
    ///   [`WsError::Closed`]. The frame is written once.
    /// - **Size limits.** An oversized message is answered by the read half
    ///   with a [`CLOSE_MESSAGE_TOO_BIG`] frame — carrying the reason chosen
    ///   by [`set_too_big_reason`](Self::set_too_big_reason), on the stream
    ///   before the split or on the [`WsReader`] after.
    /// - **Closing.** [`WsWriter::close`] / [`WsWriter::close_with`] bound the
    ///   reason and run the closing handshake, within one budget for the
    ///   write and the wait; the read half does the reading (the write half
    ///   does it itself once the read half is dropped).
    /// - **The peer closes.** [`WsReader::next`] yields the peer's close
    ///   frame once the answer to it is written, as on the stream.
    ///
    /// Once the session is closed — any of the four above, or the read half
    /// ending for any other reason (a receive error, the end of the stream);
    /// for the peer's close, from the moment the read half has read it — every
    /// [`WsWriter`] call fails with [`WsError::Closed`], a call that was
    /// waiting on the socket included, and [`WsReader::next`] reports
    /// end-of-stream. The socket is released when both halves are dropped.
    ///
    /// The reader loop is therefore what ends a session. A writer task
    /// waiting on its own queue is not on the socket and is woken by none of
    /// this: stop it when the reader loop ends — drop the queue's sender, as
    /// below, or cancel a token it selects on — and join it, since the
    /// handler is the tracked session.
    ///
    /// ```ignore
    /// let (mut writer, mut reader) = ws.split();
    /// let (tx, mut rx) = r2e::rt::sync::mpsc::channel(64);
    /// let pump = r2e::rt::spawn(async move {
    ///     while let Some(frame) = rx.recv().await {
    ///         if writer.send(frame).await.is_err() { break; }
    ///     }
    /// });
    /// while let Some(Ok(msg)) = reader.next().await {
    ///     session.apply(msg, &tx).await;
    /// }
    /// drop(tx); // ends the writer loop: peer gone, shutdown, session closed
    /// let _ = pump.await;
    /// ```
    ///
    /// The halves are meant for two tasks. Held by one task (two arms of a
    /// `select!`), a [`WsWriter::close`] awaited outside the `select!` leaves
    /// the read half alive but unpolled, so nothing reads the peer's answer
    /// and the call waits out its whole budget: drop the read half first, or
    /// do not split.
    pub fn split(self) -> (WsWriter, WsReader) {
        let protocol = self.protocol().map(str::to_owned);
        let shared = Arc::new(SplitShared {
            socket: Mutex::new(self.inner),
            protocol,
            shutdown: self.shutdown,
            close_claimed: AtomicBool::new(self.closed),
            close_started: CancelToken::new(),
            read_state: AtomicU8::new(if self.closed { READ_FINISHED } else { READ_LIVE }),
            read_over: CancelToken::new(),
        });
        if self.closed {
            shared.close_started.cancel();
            shared.read_over.cancel();
        }
        let writer = WsWriter {
            shared: shared.clone(),
        };
        let reader = WsReader {
            shared,
            too_big_reason: self.too_big_reason,
            done: self.closed,
            pending: self.pending,
        };
        (writer, reader)
    }
}

// ── Split halves ─────────────────────────────────────────────────────────

/// The read half is still reading.
const READ_LIVE: u8 = 0;
/// The read half saw the end of the stream (peer close, error, own close).
const READ_FINISHED: u8 = 1;
/// The read half was dropped before the end of the stream.
const READ_ABANDONED: u8 = 2;

/// Resolves when `token` fires; pending forever without one.
async fn fired(token: &Option<CancelToken>) {
    match token {
        Some(token) => token.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

/// The second half of a closing handshake on an unsplit socket: read and
/// discard what the peer sends until its close frame, the end of the stream
/// or an error. The caller bounds it.
///
/// Run once a close frame of ours is on the wire. Skipping it would drop the
/// socket with the peer's in-flight frames unread, which the kernel answers
/// with a reset — see the [type docs](WsStream#closing). The receive side
/// stops yielding after its first error, so the loop cannot spin.
async fn drain(socket: &mut WebSocket) {
    use crate::rt::stream::StreamExt;
    while let Some(Ok(message)) = socket.next().await {
        if matches!(message, Message::Close(_)) {
            break;
        }
    }
}

/// Run a closing handshake the application started — the write of its close
/// frame, then the wait for the peer's answer — within one budget:
/// [`CLOSE_HANDSHAKE_TIMEOUT`], cut down to
/// [`SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`] from the moment `shutdown` fires.
/// Shared by [`WsStream::close`] / [`WsStream::close_with`] and their
/// [`WsWriter`] counterparts.
///
/// `handshake` sets `written` once the frame is on the wire. When the budget
/// runs out first: `Ok(())` if it was written (the peer just never
/// answered), [`WsError::Closed`] if not (a peer that stopped reading kept
/// the write parked). Such a peer must not hold the session on the write,
/// least of all through `shutdown_grace_period`.
async fn bounded_close_handshake(
    shutdown: &Option<CancelToken>,
    written: &AtomicBool,
    handshake: impl Future<Output = Result<(), WsError>>,
) -> Result<(), WsError> {
    let budget = async {
        crate::rt::select! {
            _ = crate::rt::sleep(CLOSE_HANDSHAKE_TIMEOUT) => {}
            _ = async {
                fired(shutdown).await;
                crate::rt::sleep(SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT).await;
            } => {}
        }
    };
    // `biased`, budget first: a peer flooding the socket keeps `handshake`
    // spending the task's coop budget, after which a timer polled second
    // never fires. A handshake that finished in an earlier poll already won.
    crate::rt::select! {
        biased;
        _ = budget => {
            if written.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(WsError::Closed)
            }
        }
        done = handshake => done,
    }
}

/// The bounded wait of a `next` that owes the peer a frame — the answer to
/// its close, a `1009` — for `write` to put it on the wire, within the budget
/// of [`bounded_close_handshake`]. Best effort: the caller yields what it
/// read either way.
async fn bounded_answer(
    shutdown: &Option<CancelToken>,
    write: impl Future<Output = Result<(), crate::http::Error>>,
) {
    let answer = async {
        let _ = write.await;
        Ok(())
    };
    let _ = bounded_close_handshake(shutdown, &AtomicBool::new(true), answer).await;
}

fn going_away_frame() -> CloseFrame {
    CloseFrame {
        code: CLOSE_GOING_AWAY,
        reason: "server shutting down".into(),
    }
}

/// What the two halves of a [`WsStream::split`] share.
///
/// The socket sits behind a mutex that is only ever held for the duration of
/// one `poll_*` call — never across an await — so a read parked on an idle
/// peer does not hold up a write. The socket keeps one waker per direction:
/// the read half is the only one that reads while it lives, and a
/// [`WsWriter`] call that the read half's own close frame could leave without
/// a wake-up is woken through `close_started` instead.
struct SplitShared {
    socket: Mutex<WebSocket>,
    /// The negotiated subprotocol, read before the split.
    protocol: Option<String>,
    shutdown: Option<CancelToken>,
    /// Taken by the half that writes this session's close frame, so there is
    /// exactly one: 1001, 1009 or the application's own.
    close_claimed: AtomicBool,
    /// Fired with the claim: ends the other half's pending call.
    close_started: CancelToken,
    /// `READ_LIVE` / `READ_FINISHED` / `READ_ABANDONED`.
    read_state: AtomicU8,
    /// Fired when the read half stops reading, finished or dropped.
    read_over: CancelToken,
}

impl SplitShared {
    fn socket(&self) -> MutexGuard<'_, WebSocket> {
        // Nothing is left half-done under the lock: a panic in a `poll_*`
        // leaves the socket as usable as it was.
        self.socket.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn recv(&self) -> Option<Result<Message, crate::http::Error>> {
        std::future::poll_fn(|cx| Pin::new(&mut *self.socket()).poll_next(cx)).await
    }

    /// One sink poll under the socket lock. Once enqueued, the message
    /// stays consumed even when flushing needs another poll.
    fn poll_write(
        socket: &mut WebSocket,
        cx: &mut Context<'_>,
        msg: &mut Option<Message>,
        flush: bool,
    ) -> Poll<Result<(), crate::http::Error>> {
        if msg.is_some() {
            std::task::ready!(Pin::new(&mut *socket).poll_ready(cx))?;
            if let Some(msg) = msg.take() {
                Pin::new(&mut *socket).start_send(msg)?;
            }
        }
        if flush {
            Pin::new(socket).poll_flush(cx)
        } else {
            Poll::Ready(Ok(()))
        }
    }

    async fn flush(&self) -> Result<(), crate::http::Error> {
        std::future::poll_fn(|cx| Pin::new(&mut *self.socket()).poll_flush(cx)).await
    }

    /// The half that claimed the close owns the sink until the answer
    /// finishes or its deadline expires.
    async fn send(&self, msg: Message) -> Result<(), crate::http::Error> {
        let mut msg = Some(msg);
        std::future::poll_fn(|cx| Self::poll_write(&mut self.socket(), cx, &mut msg, true)).await
    }

    /// Send a close frame of ours. When the socket refuses it — the peer's
    /// close frame was read first — flush what is queued instead: the answer
    /// to that frame, which nothing else would write.
    async fn send_close(&self, frame: CloseFrame) -> Result<(), crate::http::Error> {
        let sent = self.send(Message::Close(Some(frame))).await;
        if sent.is_err() {
            let _ = self.flush().await;
        }
        sent
    }

    /// Flush, then send a close frame carrying no status code.
    async fn close(&self) -> Result<(), crate::http::Error> {
        std::future::poll_fn(|cx| Pin::new(&mut *self.socket()).poll_close(cx)).await
    }

    /// Take the right to write this session's close frame. `true` once.
    fn claim_close(&self) -> bool {
        let claimed = !self.close_claimed.swap(true, Ordering::AcqRel);
        if claimed {
            self.close_started.cancel();
        }
        claimed
    }

    fn close_claimed(&self) -> bool {
        self.close_claimed.load(Ordering::Acquire)
    }

    /// Read and discard until the peer's close frame, the end of the stream
    /// or an error. The caller bounds it.
    async fn drain(&self) {
        while let Some(Ok(message)) = self.recv().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    }

    /// The write half's share of the closing handshake: wait for the read
    /// half to see the peer's answer, and read it here when that half is
    /// gone. The caller bounds it.
    async fn await_read_side(&self) {
        self.read_over.cancelled().await;
        if self.read_state.load(Ordering::Acquire) == READ_ABANDONED {
            self.drain().await;
        }
    }

    fn end_read(&self, state: u8) {
        let _ = self.read_state.compare_exchange(
            READ_LIVE,
            state,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.read_over.cancel();
    }
}

/// The write half of a [`WsStream::split`].
///
/// Same sending surface as [`WsStream`] — `send*` queue and flush, `feed*`
/// queue only, [`flush`](Self::flush), [`close`](Self::close) /
/// [`close_with`](Self::close_with) — with one more outcome: every call fails
/// with [`WsError::Closed`] once the session is closed (the app shutting
/// down, an oversized message refused by the read half, a `close*` call, or
/// the read half ending: the peer's close frame, a receive error, the end of
/// the stream). A call that fails that way has written nothing, or a part of
/// what was queued. A write failure met before the read half has ended — a
/// connection that broke under a send — is still [`WsError::Send`]. `Send`,
/// so it can
/// move to its own task.
pub struct WsWriter {
    shared: Arc<SplitShared>,
}

impl WsWriter {
    /// The subprotocol negotiated for this session — see
    /// [`WsStream::protocol`].
    pub fn protocol(&self) -> Option<&str> {
        self.shared.protocol.as_deref()
    }

    /// The app shutdown token this session observes, if any.
    pub fn shutdown_token(&self) -> Option<&CancelToken> {
        self.shared.shutdown.as_ref()
    }

    /// Resolves when the app starts shutting down — see
    /// [`WsStream::shutdown_requested`]. For a writer loop that waits on its
    /// own queue: `rt::select!` this against the queue.
    pub fn shutdown_requested(
        &self,
    ) -> impl std::future::Future<Output = ()> + Send + 'static + use<> {
        let token = self.shared.shutdown.clone();
        async move { fired(&token).await }
    }

    /// Run one write, unless the session is closed or closes meanwhile.
    ///
    /// `biased`, shutdown first: once it has fired nothing but the going-away
    /// frame leaves this half. `close_started` also covers the wake-up the
    /// read half's own close frame can take from a write parked on the socket.
    async fn write(&mut self, mut msg: Option<Message>, flush: bool) -> Result<(), WsError> {
        let shared = &*self.shared;
        if shared.close_claimed() {
            return Err(WsError::Closed);
        }
        let op = std::future::poll_fn(|cx| {
            let mut socket = shared.socket();
            // The reader can claim the close and park its reply between
            // select! checking close_started and this poll acquiring the
            // lock. Polling the sink then would replace the reply's only
            // write waker with one belonging to a cancelled send.
            if shared.close_claimed() {
                return Poll::Ready(Err(WsError::Closed));
            }
            SplitShared::poll_write(&mut socket, cx, &mut msg, flush).map_err(WsError::Send)
        });
        let written = crate::rt::select! {
            biased;
            _ = fired(&shared.shutdown) => None,
            _ = shared.close_started.cancelled() => return Err(WsError::Closed),
            written = op => Some(written),
        };
        match written {
            // A write that lost the socket to a close claimed meanwhile.
            Some(Err(_)) if shared.close_claimed() => Err(WsError::Closed),
            Some(written) => written,
            None => {
                self.go_away().await;
                Err(WsError::Closed)
            }
        }
    }

    /// The app is shutting down: write the going-away frame unless the read
    /// half already did, and give the peer the shutdown budget to answer.
    async fn go_away(&mut self) {
        let shared = &*self.shared;
        let _ = crate::rt::timeout(SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT, async {
            if shared.claim_close()
                && shared.send_close(going_away_frame()).await.is_ok()
            {
                shared.await_read_side().await;
            }
        })
        .await;
    }

    /// Send a raw message: queue it and flush the socket.
    pub async fn send(&mut self, msg: Message) -> Result<(), WsError> {
        self.write(Some(msg), true).await
    }

    /// Send a text message.
    pub async fn send_text(&mut self, text: impl Into<String>) -> Result<(), WsError> {
        self.send(Message::Text(text.into().into())).await
    }

    /// Send a JSON-serialized message.
    pub async fn send_json<T: Serialize>(&mut self, data: &T) -> Result<(), WsError> {
        let json = crate::json::to_string(data).map_err(WsError::Json)?;
        self.send_text(json).await
    }

    /// Send a binary message.
    pub async fn send_binary(&mut self, data: impl Into<bytes::Bytes>) -> Result<(), WsError> {
        self.send(Message::Binary(data.into())).await
    }

    /// Queue a raw message **without** flushing — see [`WsStream::feed`].
    pub async fn feed(&mut self, msg: Message) -> Result<(), WsError> {
        self.write(Some(msg), false).await
    }

    /// Queue a text message without flushing.
    pub async fn feed_text(&mut self, text: impl Into<String>) -> Result<(), WsError> {
        self.feed(Message::Text(text.into().into())).await
    }

    /// Queue a binary message without flushing.
    pub async fn feed_binary(&mut self, data: impl Into<bytes::Bytes>) -> Result<(), WsError> {
        self.feed(Message::Binary(data.into())).await
    }

    /// Flush every queued frame to the socket.
    pub async fn flush(&mut self) -> Result<(), WsError> {
        self.write(None, true).await
    }

    /// Flush queued frames, send a close frame carrying no status code, and
    /// run the closing handshake — see [`WsStream::close`].
    ///
    /// The peer's answer is read by the [`WsReader`], which discards what
    /// arrives in the meantime and whose `next` then reports end-of-stream.
    /// With the read half dropped, the answer is read here.
    ///
    /// One budget covers writing the close frame and waiting for the answer:
    /// [`CLOSE_HANDSHAKE_TIMEOUT`], cut down to
    /// [`SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT`] from the moment the app starts
    /// shutting down, as for [`WsStream::close`].
    /// `Ok(())` means the frame was written, answered or not.
    /// Fails with [`WsError::Closed`] when the session was already closed,
    /// or when the frame could not be written within the budget (a peer that
    /// stopped reading); the session counts as closed either way.
    pub async fn close(&mut self) -> Result<(), WsError> {
        let shared = self.shared.clone();
        if !shared.claim_close() {
            return Err(WsError::Closed);
        }
        self.close_handshake(shared.close()).await
    }

    /// Flush queued frames, send a close frame with `code` and `reason`, and
    /// run the closing handshake — see [`WsStream::close_with`]: the reason
    /// is truncated to 123 bytes the same way. Otherwise identical to
    /// [`close`](Self::close).
    pub async fn close_with(
        &mut self,
        code: u16,
        reason: impl Into<String>,
    ) -> Result<(), WsError> {
        let shared = self.shared.clone();
        if !shared.claim_close() {
            return Err(WsError::Closed);
        }
        let frame = CloseFrame {
            code,
            reason: bound_close_reason(reason.into()).into(),
        };
        self.close_handshake(shared.send_close(frame)).await
    }

    /// Write this session's close frame through `write` — the close is
    /// already claimed — then wait for the read side to see the peer's
    /// answer.
    ///
    /// Within the one budget of [`bounded_close_handshake`], shared with the
    /// unsplit [`WsStream::close`].
    async fn close_handshake(
        &mut self,
        write: impl Future<Output = Result<(), crate::http::Error>>,
    ) -> Result<(), WsError> {
        let shared = &*self.shared;
        let written = AtomicBool::new(false);
        bounded_close_handshake(&shared.shutdown, &written, async {
            write.await.map_err(WsError::Send)?;
            written.store(true, Ordering::Release);
            shared.await_read_side().await;
            Ok(())
        })
        .await
    }
}

/// The read half of a [`WsStream::split`].
///
/// Same receiving surface as [`WsStream`] — [`next`](Self::next),
/// [`next_text`](Self::next_text), [`next_json`](Self::next_json) — and the
/// same guard: end-of-stream with a [`CLOSE_GOING_AWAY`] frame when the app
/// shuts down, a [`CLOSE_MESSAGE_TOO_BIG`] frame for an oversized message.
/// It also reports end-of-stream once the [`WsWriter`] has closed the
/// session. `Send`, so it can move to its own task.
///
/// Keep it alive, and polled, for as long as the session lasts: reading is
/// what answers pings and the peer's close frame, and what finishes a
/// [`WsWriter::close`]. Dropping it stops all three.
pub struct WsReader {
    shared: Arc<SplitShared>,
    too_big_reason: Option<TooBigReason>,
    /// The stream is over: every later receive reports end-of-stream.
    done: bool,
    /// What `next` read and still owes its caller — see [`WsStream`].
    pending: Option<Result<Message, WsError>>,
}

/// What ended a [`WsReader`]'s wait.
enum ReadEvent {
    Shutdown,
    /// The write half is closing the session.
    Closing,
    Frame(Option<Result<Message, crate::http::Error>>),
}

impl WsReader {
    /// The subprotocol negotiated for this session — see
    /// [`WsStream::protocol`].
    pub fn protocol(&self) -> Option<&str> {
        self.shared.protocol.as_deref()
    }

    /// The app shutdown token this session observes, if any.
    pub fn shutdown_token(&self) -> Option<&CancelToken> {
        self.shared.shutdown.as_ref()
    }

    /// Resolves when the app starts shutting down — see
    /// [`WsStream::shutdown_requested`].
    pub fn shutdown_requested(
        &self,
    ) -> impl std::future::Future<Output = ()> + Send + 'static + use<> {
        let token = self.shared.shutdown.clone();
        async move { fired(&token).await }
    }

    /// Choose the reason of the [`CLOSE_MESSAGE_TOO_BIG`] close frame — see
    /// [`WsStream::set_too_big_reason`]. A wording set on the stream before
    /// the split is already in place.
    pub fn set_too_big_reason<F>(&mut self, reason: F)
    where
        F: FnOnce(MessageTooBig) -> String + Send + 'static,
    {
        self.too_big_reason = Some(Box::new(reason));
    }

    fn finish(&mut self) {
        self.done = true;
        // Every way the read half ends closes the session for the write half
        // too — a receive error and the end of the stream included, which
        // claim nothing on their own: a writer parked on a peer that no
        // longer reads is released with `Closed` instead of staying there
        // until shutdown. A no-op when the close was already claimed.
        self.shared.claim_close();
        self.shared.end_read(READ_FINISHED);
    }

    /// Receive the next message, or `None` when the connection is closed, the
    /// app is shutting down or the [`WsWriter`] has closed the session.
    ///
    /// Behaves like [`WsStream::next`] on shutdown (a [`CLOSE_GOING_AWAY`]
    /// frame, the closing handshake, then `None`) and on an oversized message
    /// (`Some(Err(WsError::Recv(_)))` after a [`CLOSE_MESSAGE_TOO_BIG`]
    /// frame, then `None`). After a [`WsWriter::close`] /
    /// [`WsWriter::close_with`] it reads, and discards, up to the peer's
    /// close frame — for at most [`CLOSE_HANDSHAKE_TIMEOUT`] — then reports
    /// `None`. A close frame from the peer is yielded once its answer has
    /// been written, and the next call reports `None`. Bounded and
    /// cancel-safe as [`WsStream::next`] is.
    pub async fn next(&mut self) -> Option<Result<Message, WsError>> {
        if self.pending.is_some() {
            return self.pending.take();
        }
        if self.done {
            return None;
        }
        let shared = self.shared.clone();
        // `biased`: shutdown, then a close begun by the write half, win over a
        // busy socket. Every arm is cancel-safe — a dropped `recv` holds no
        // frame.
        let event = crate::rt::select! {
            biased;
            _ = fired(&shared.shutdown) => ReadEvent::Shutdown,
            _ = shared.close_started.cancelled() => ReadEvent::Closing,
            frame = shared.recv() => ReadEvent::Frame(frame),
        };
        match event {
            ReadEvent::Shutdown => {
                // One budget for the write and the wait, as on the unsplit
                // stream. The write half may have written the frame already.
                let _ = crate::rt::timeout(SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT, async {
                    if !shared.claim_close()
                        || shared
                            .send(Message::Close(Some(going_away_frame())))
                            .await
                            .is_ok()
                    {
                        shared.drain().await;
                    }
                })
                .await;
                self.finish();
                None
            }
            ReadEvent::Closing => {
                let _ = crate::rt::timeout(CLOSE_HANDSHAKE_TIMEOUT, shared.drain()).await;
                self.finish();
                None
            }
            ReadEvent::Frame(None) => {
                self.finish();
                None
            }
            ReadEvent::Frame(Some(Ok(message))) => {
                if !matches!(message, Message::Close(_)) {
                    return Some(Ok(message));
                }
                // The peer closed: the session is closed for the write half
                // too, and a write parked on the socket is released before
                // this touches it. The socket only queued its answer, so
                // flush it — unless the write half is writing a close of its
                // own, which carries it. The frame is parked first: a call
                // cancelled in the wait still yields it.
                let answer = shared.claim_close();
                self.finish();
                self.pending = Some(Ok(message));
                if answer {
                    bounded_answer(&shared.shutdown, shared.flush()).await;
                }
                self.pending.take()
            }
            ReadEvent::Frame(Some(Err(error))) => {
                let refusal = (crate::http::ws::is_message_too_big(&error)
                    && shared.claim_close())
                .then(|| CloseFrame {
                    code: CLOSE_MESSAGE_TOO_BIG,
                    reason: too_big_close_reason(self.too_big_reason.take(), &error).into(),
                });
                // The receive side yields nothing after its first error.
                self.finish();
                self.pending = Some(Err(WsError::Recv(error)));
                if let Some(frame) = refusal {
                    let write = shared.send(Message::Close(Some(frame)));
                    bounded_answer(&shared.shutdown, write).await;
                }
                self.pending.take()
            }
        }
    }

    /// Receive the next text message, skipping non-text messages.
    pub async fn next_text(&mut self) -> Option<Result<String, WsError>> {
        loop {
            match self.next().await? {
                Ok(Message::Text(text)) => return Some(Ok(text.to_string())),
                Ok(Message::Close(_)) => return None,
                Err(e) => return Some(Err(e)),
                _ => continue,
            }
        }
    }

    /// Receive the next message and deserialize as JSON.
    pub async fn next_json<T: DeserializeOwned>(&mut self) -> Option<Result<T, WsError>> {
        loop {
            match self.next().await? {
                Ok(Message::Text(bytes)) => {
                    return Some(crate::json::from_slice(bytes.as_bytes()).map_err(WsError::Json));
                }
                Ok(Message::Close(_)) => return None,
                Err(e) => return Some(Err(e)),
                _ => continue,
            }
        }
    }
}

impl Drop for WsReader {
    fn drop(&mut self) {
        self.shared.end_read(READ_ABANDONED);
    }
}

/// `Sink<Message>` bridge: `poll_ready`/`start_send` queue, `poll_flush`
/// writes, `poll_close` flushes then closes — the same semantics as the
/// inherent `feed`/`flush`/`close`, exposed for `SinkExt` combinators.
impl Sink<Message> for WsStream {
    type Error = WsError;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), WsError>> {
        Pin::new(&mut self.inner)
            .poll_ready(cx)
            .map_err(WsError::Send)
    }

    fn start_send(mut self: Pin<&mut Self>, item: Message) -> Result<(), WsError> {
        Pin::new(&mut self.inner)
            .start_send(item)
            .map_err(WsError::Send)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), WsError>> {
        Pin::new(&mut self.inner)
            .poll_flush(cx)
            .map_err(WsError::Send)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), WsError>> {
        Pin::new(&mut self.inner)
            .poll_close(cx)
            .map_err(WsError::Send)
    }
}

// ── WsHandler trait ──────────────────────────────────────────────────────

/// Optional lifecycle trait for structured WebSocket handling.
///
/// The framework runs the message loop; you implement the callbacks.
#[allow(unused_variables)]
pub trait WsHandler: Send + 'static {
    /// Called when the WebSocket connection is established.
    fn on_connect(&mut self, ws: &mut WsStream) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// Called for each received message.
    fn on_message(&mut self, ws: &mut WsStream, msg: Message) -> impl Future<Output = ()> + Send;

    /// Called when the connection closes.
    fn on_close(&mut self) -> impl Future<Output = ()> + Send {
        async {}
    }
}

/// Run a WsHandler on a WsStream. Called by generated code.
///
/// The loop sits on [`WsStream::next`], so it ends on app shutdown for free:
/// the stream sends [`CLOSE_GOING_AWAY`] and reports end-of-stream, and
/// `on_close` still runs — inside the `shutdown_grace_period` budget, since the
/// session is a tracked task.
pub async fn run_ws_handler(mut ws: WsStream, mut handler: impl WsHandler) {
    handler.on_connect(&mut ws).await;
    while let Some(Ok(msg)) = ws.next().await {
        if matches!(msg, Message::Close(_)) {
            break;
        }
        handler.on_message(&mut ws, msg).await;
    }
    handler.on_close().await;
}

// ── WsBroadcaster ────────────────────────────────────────────────────────

/// Broadcast message wrapper with optional sender exclusion.
#[derive(Clone)]
struct BroadcastMessage {
    data: Arc<Message>,
    sender_id: Option<u64>,
}

/// Multi-client WebSocket broadcaster.
///
/// Clone + Send + Sync — injectable via `#[inject]`.
#[derive(Clone)]
pub struct WsBroadcaster {
    tx: broadcast::Sender<BroadcastMessage>,
    /// Per-broadcaster client id counter. Scoped to this instance so
    /// tests and independent broadcasters get fresh, predictable ids.
    next_client_id: Arc<AtomicU64>,
}

impl WsBroadcaster {
    /// Create a new broadcaster with the given channel capacity.
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            next_client_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Broadcast a text message to all subscribers.
    pub fn send_text(&self, text: impl Into<String>) {
        let s: String = text.into();
        let _ = self.tx.send(BroadcastMessage {
            data: Arc::new(Message::Text(s.into())),
            sender_id: None,
        });
    }

    /// Broadcast a JSON-serialized message.
    pub fn send_json<T: Serialize>(&self, data: &T) -> Result<(), crate::json::JsonError> {
        let json = crate::json::to_string(data)?;
        self.send_text(json);
        Ok(())
    }

    /// Broadcast a raw message.
    pub fn send(&self, msg: Message) {
        let _ = self.tx.send(BroadcastMessage {
            data: Arc::new(msg),
            sender_id: None,
        });
    }

    /// Broadcast a text message, excluding the sender.
    pub fn send_text_from(&self, sender_id: u64, text: impl Into<String>) {
        let s: String = text.into();
        let _ = self.tx.send(BroadcastMessage {
            data: Arc::new(Message::Text(s.into())),
            sender_id: Some(sender_id),
        });
    }

    /// Broadcast a JSON message, excluding the sender.
    pub fn send_json_from<T: Serialize>(
        &self,
        sender_id: u64,
        data: &T,
    ) -> Result<(), crate::json::JsonError> {
        let json = crate::json::to_string(data)?;
        self.send_text_from(sender_id, json);
        Ok(())
    }

    /// Broadcast a raw message, excluding the sender.
    pub fn send_from(&self, sender_id: u64, msg: Message) {
        let _ = self.tx.send(BroadcastMessage {
            data: Arc::new(msg),
            sender_id: Some(sender_id),
        });
    }

    /// Create a receiver for a new client.
    pub fn subscribe(&self) -> WsBroadcastReceiver {
        WsBroadcastReceiver {
            rx: self.tx.subscribe(),
            client_id: self.next_client_id.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Number of active subscribers on this broadcaster.
    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Returns true when no sent message is still pending for any subscriber.
    ///
    /// Matches [`broadcast::Sender::is_empty`] — reflects the slowest
    /// receiver, not a sum across receivers.
    pub fn is_empty(&self) -> bool {
        self.tx.is_empty()
    }
}

/// Receiver end of a WsBroadcaster subscription.
pub struct WsBroadcastReceiver {
    rx: broadcast::Receiver<BroadcastMessage>,
    client_id: u64,
}

impl WsBroadcastReceiver {
    /// Returns this receiver's unique client ID (for use with `send_*_from`).
    pub fn client_id(&self) -> u64 {
        self.client_id
    }

    /// Receive the next broadcast message, skipping messages sent by this client.
    ///
    /// Returns the message as an `Arc<Message>` — the broadcaster already keeps
    /// each payload in an `Arc`, so this hands out a cheap clone of the pointer
    /// rather than cloning the full frame bytes. Call `(*msg).clone()` if you
    /// need an owned `Message`.
    pub async fn recv(&mut self) -> Option<Arc<Message>> {
        loop {
            match self.rx.recv().await {
                Ok(msg) => {
                    if msg.sender_id == Some(self.client_id) {
                        continue; // skip own messages
                    }
                    return Some(msg.data);
                }
                Err(broadcast::error::RecvError::Closed) => return None,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
            }
        }
    }
}

// ── WsRooms ──────────────────────────────────────────────────────────────

/// Keyed manager for per-resource WebSocket broadcasters.
///
/// Defaults `K = String` for the common "named chat room" case; parameterize
/// over the key type for typed identifiers (`Uuid`, `UserId`, …). Mirrors
/// [`crate::web::sse::SseRooms`].
///
/// Clone + Send + Sync (provided `K` is `Send + Sync`) — injectable via
/// `#[inject]`.
#[derive(Clone)]
pub struct WsRooms<K = String>
where
    K: Eq + Hash,
{
    rooms: Arc<DashMap<K, WsBroadcaster>>,
    capacity: usize,
}

impl<K> WsRooms<K>
where
    K: Eq + Hash,
{
    /// Create a new room manager with the given per-room channel capacity.
    pub fn new(capacity: usize) -> Self {
        Self {
            rooms: Arc::new(DashMap::new()),
            capacity,
        }
    }

    /// Get or create a broadcaster for the given key.
    pub fn room(&self, key: K) -> WsBroadcaster {
        self.rooms
            .entry(key)
            .or_insert_with(|| WsBroadcaster::new(self.capacity))
            .clone()
    }

    /// Remove and drop the broadcaster for `key`, if any.
    pub fn remove<Q>(&self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.rooms.remove(key);
    }

    /// Drop rooms whose broadcaster has no active subscribers. Call
    /// periodically (or at the end of a workflow) to avoid unbounded
    /// growth when callers forget to `remove(key)` on completion.
    ///
    /// Returns the number of rooms removed.
    pub fn reap_empty(&self) -> usize {
        let before = self.rooms.len();
        self.rooms
            .retain(|_k, broadcaster| broadcaster.subscriber_count() > 0);
        before - self.rooms.len()
    }

    /// Returns the number of active rooms.
    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    /// Returns true if there are no active rooms.
    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }
}
