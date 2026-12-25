use std::borrow::Borrow;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::http::ws::Message;
use crate::rt::sync::broadcast;
use dashmap::DashMap;
use serde::Serialize;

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
