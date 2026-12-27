use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::http::ws::{CloseFrame, Message, WebSocket};
use crate::rt::CancelToken;
use futures_util::{Sink, SinkExt};
use serde::{de::DeserializeOwned, Serialize};

use super::split::{
    bounded_answer, bounded_close_handshake, drain, fired, going_away_frame, SplitShared,
    WsReader, WsWriter, READ_FINISHED, READ_LIVE,
};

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
    pub(super) inner: WebSocket,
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
pub(super) fn bound_close_reason(mut reason: String) -> String {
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
pub(super) type TooBigReason = Box<dyn FnOnce(MessageTooBig) -> String + Send>;

/// The reason of the [`CLOSE_MESSAGE_TOO_BIG`] frame answering `error`: the
/// session's wording when it set one and the sizes are known, the fixed
/// `"message too big"` otherwise. Bounded like any close reason.
pub(super) fn too_big_close_reason(hook: Option<TooBigReason>, error: &crate::http::Error) -> String {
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
        async move { fired(&token).await }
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
        let frame = going_away_frame();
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

