use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use crate::http::ws::{CloseFrame, Message, MessageTooBig, WebSocket};
use crate::rt::CancelToken;
use futures_util::{Sink, Stream};
use serde::{de::DeserializeOwned, Serialize};

use super::stream::{
    bound_close_reason, too_big_close_reason, TooBigReason, WsError, WsStream, CLOSE_GOING_AWAY,
    CLOSE_HANDSHAKE_TIMEOUT, CLOSE_MESSAGE_TOO_BIG, SHUTDOWN_CLOSE_HANDSHAKE_TIMEOUT,
};

// ── Split halves ─────────────────────────────────────────────────────────

/// The read half is still reading.
pub(super) const READ_LIVE: u8 = 0;
/// The read half saw the end of the stream (peer close, error, own close).
pub(super) const READ_FINISHED: u8 = 1;
/// The read half was dropped before the end of the stream.
const READ_ABANDONED: u8 = 2;

/// Resolves when `token` fires; pending forever without one.
pub(super) async fn fired(token: &Option<CancelToken>) {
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
pub(super) async fn drain(socket: &mut WebSocket) {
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
pub(super) async fn bounded_close_handshake(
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
pub(super) async fn bounded_answer(
    shutdown: &Option<CancelToken>,
    write: impl Future<Output = Result<(), crate::http::Error>>,
) {
    let answer = async {
        let _ = write.await;
        Ok(())
    };
    let _ = bounded_close_handshake(shutdown, &AtomicBool::new(true), answer).await;
}

pub(super) fn going_away_frame() -> CloseFrame {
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
pub(super) struct SplitShared {
    pub(super) socket: Mutex<WebSocket>,
    /// The negotiated subprotocol, read before the split.
    pub(super) protocol: Option<String>,
    pub(super) shutdown: Option<CancelToken>,
    /// Taken by the half that writes this session's close frame, so there is
    /// exactly one: 1001, 1009 or the application's own.
    pub(super) close_claimed: AtomicBool,
    /// Fired with the claim: ends the other half's pending call.
    pub(super) close_started: CancelToken,
    /// `READ_LIVE` / `READ_FINISHED` / `READ_ABANDONED`.
    pub(super) read_state: AtomicU8,
    /// Fired when the read half stops reading, finished or dropped.
    pub(super) read_over: CancelToken,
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
    pub(super) async fn drain(&self) {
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
    pub(super) shared: Arc<SplitShared>,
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
    pub(super) shared: Arc<SplitShared>,
    pub(super) too_big_reason: Option<TooBigReason>,
    /// The stream is over: every later receive reports end-of-stream.
    pub(super) done: bool,
    /// What `next` read and still owes its caller — see [`WsStream`].
    pub(super) pending: Option<Result<Message, WsError>>,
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

