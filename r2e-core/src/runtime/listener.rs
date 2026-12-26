//! Handover-aware TCP listener for [`ServeContext::bind_tcp`](crate::ServeContext::bind_tcp)
//! and `r2e dev` hot-reload socket reuse.

use crate::rt::CancelToken;

/// A listener handed out by [`ServeContext::bind_tcp`](crate::ServeContext::bind_tcp).
///
/// `handover` is cancelled when a later dev-reload cycle takes the same
/// socket (never in production). Serve through [`into_incoming`](Self::into_incoming):
/// the stream checks the handover before every accept and, when it ends (or is
/// dropped) — or when [`stop_signal`](Self::stop_signal) resolves — tells the
/// store this holder has released the socket.
pub struct BoundListener {
    /// The bound socket.
    pub listener: crate::rt::TcpListener,
    /// Fires when a later cycle takes over the socket.
    pub handover: CancelToken,
    /// Cancelled on drop: "this holder no longer accepts".
    pub(crate) release: ReleaseGuard,
}

/// Fires its token on drop — the holder's acknowledgement that it stopped
/// accepting (whether it exited cleanly, was dropped, or never served).
pub(crate) struct ReleaseGuard(pub(crate) CancelToken);

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl BoundListener {
    /// A future that resolves when either the given shutdown token or the
    /// handover token fires — the signal to stop accepting connections.
    pub fn stop_signal(
        &self,
        shutdown: CancelToken,
    ) -> impl std::future::Future<Output = ()> + Send + 'static + use<> {
        let handover = self.handover.clone();
        let released = self.release.0.clone();
        async move {
            crate::rt::select! {
                _ = shutdown.cancelled() => {}
                _ = handover.cancelled() => {}
            }
            released.cancel();
        }
    }

    /// Turn the listener into an accept stream that ends on `shutdown` or on
    /// the handover, checking those *before* every accept — so a queued
    /// connection is never taken once the stop was signalled — and releases
    /// the socket to the next holder when it ends or is dropped.
    pub fn into_incoming(self, shutdown: CancelToken) -> HandoverIncoming {
        let stop = Box::pin(self.stop_signal(shutdown));
        HandoverIncoming {
            listener: self.listener,
            stop,
            release: Some(self.release),
            done: false,
        }
    }
}

/// Accept stream of a [`BoundListener`] — see [`BoundListener::into_incoming`].
///
/// Yields `Result<TcpStream, io::Error>`; ends (`None`) once the stop signal
/// fired. Ending, or dropping the stream, releases the socket to the next
/// dev-reload holder.
pub struct HandoverIncoming {
    listener: crate::rt::TcpListener,
    stop: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
    release: Option<ReleaseGuard>,
    done: bool,
}

impl HandoverIncoming {
    /// Local address of the underlying socket.
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.listener.local_addr()
    }
}

impl futures_core::Stream for HandoverIncoming {
    type Item = Result<crate::rt::TcpStream, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        if self.done {
            return Poll::Ready(None);
        }
        // Stop signal first, then accept: never take a connection once the
        // stop (shutdown or handover) is observable.
        if self.stop.as_mut().poll(cx).is_ready() {
            self.done = true;
            // Acknowledge: the next holder may start serving now.
            drop(self.release.take());
            return Poll::Ready(None);
        }
        match self.listener.poll_accept(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok((stream, _))) => Poll::Ready(Some(Ok(stream))),
            Poll::Ready(Err(e)) => Poll::Ready(Some(Err(e))),
        }
    }
}
