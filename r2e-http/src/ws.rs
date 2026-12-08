pub use axum::extract::ws::{
    rejection::WebSocketUpgradeRejection, CloseFrame, Message, WebSocket, WebSocketUpgrade,
};

/// Whether a receive error means the peer sent a message or a frame larger
/// than the session accepts (`max_message_size` / `max_frame_size`).
///
/// The backend reports every receive failure as one opaque [`Error`](crate::Error);
/// this reads the protocol error underneath it. `r2e-core` uses it to answer
/// with a `1009 Message Too Big` close frame instead of dropping the socket.
#[must_use]
pub fn is_message_too_big(err: &crate::Error) -> bool {
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(tungstenite::Error::Capacity(_)) = cause.downcast_ref::<tungstenite::Error>() {
            return true;
        }
        source = cause.source();
    }
    false
}

/// What an oversized message or frame measured against the bound it broke.
///
/// Read from a receive error by [`message_too_big`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MessageTooBig {
    /// The size, in bytes, that broke the bound: the length a frame announced
    /// in its header (it is refused before its payload is read), or what a
    /// fragmented message had accumulated when it passed the bound.
    pub size: usize,
    /// The bound, in bytes, that was in force for that frame or message.
    pub limit: usize,
}

/// The sizes behind a receive error for which [`is_message_too_big`] holds:
/// what the peer sent and the bound it broke. `None` for any other error.
#[must_use]
pub fn message_too_big(err: &crate::Error) -> Option<MessageTooBig> {
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(tungstenite::Error::Capacity(
            tungstenite::error::CapacityError::MessageTooLong { size, max_size },
        )) = cause.downcast_ref::<tungstenite::Error>()
        {
            return Some(MessageTooBig {
                size: *size,
                limit: *max_size,
            });
        }
        source = cause.source();
    }
    None
}
