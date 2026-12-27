use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use iggy::prelude::{Identifier, IggyClient};
use r2e_core::rt::CancelToken;

use r2e_events::backend::{BackendState, PendingRequests};

use crate::batcher::BatcherSlot;
use crate::config::IggyConfig;

/// Shared inner state for `IggyEventBus`, behind an `Arc`.
pub(crate) struct IggyInner {
    pub config: IggyConfig,
    pub client: Arc<IggyClient>,
    pub state: Arc<BackendState>,
    /// Per-bus-instance nonce (minted in the builder). Distinguishes two bus
    /// instances sharing a config within one process so their reply topics and
    /// standalone reply-consumer names never collide.
    pub instance_id: u64,
    /// Cached instance-private reply topic (`<consumer_group>.replies.<id-hex>`),
    /// derived once from `instance_id` instead of per request.
    pub reply_topic: String,
    /// Cached `Identifier` for the stream name — constant for the bus lifetime,
    /// avoids re-parsing on every publish.
    pub stream_id: Identifier,
    /// Cached `Identifier`s for topic names, populated on first use per topic.
    /// Avoids `Identifier::named()` parsing on every publish.
    pub topic_ids: RwLock<HashMap<Arc<str>, Identifier>>,
    /// Correlation map for in-flight request-reply calls (`request`/`respond`).
    pub pending: Arc<PendingRequests>,
    /// Cancellation token for the lazily-started per-process reply poller
    /// (`None` until the first request).
    pub reply_poller: Mutex<Option<CancelToken>>,
    /// Lazily-started producer batcher for `emit_nowait` / `emit_nowait_with`.
    pub batcher: Mutex<BatcherSlot>,
}
