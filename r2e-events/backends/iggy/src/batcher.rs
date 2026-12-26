use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iggy::prelude::{Identifier, IggyClient, IggyMessage, MessageClient, Partitioning};
use r2e_core::rt;
use r2e_events::EventBusError;

use crate::error::map_iggy_error;

/// Capacity of the bounded channel feeding the producer batcher.
pub(crate) const BATCHER_CHANNEL_CAPACITY: usize = 1024;

/// Maximum number of queued emits coalesced into a single flush cycle.
pub(crate) const DEFAULT_MAX_BATCH_SIZE: usize = 128;

/// Maximum time the batcher waits after the first item to coalesce additional
/// emits into the same `send_messages` RPC.
pub(crate) const DEFAULT_LINGER: Duration = Duration::from_millis(2);

/// Coalescing key for outgoing Iggy messages: messages sharing the same topic
/// and partition key are sent in one `send_messages` call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BatchKey {
    pub topic: Arc<str>,
    pub partition_key: Option<String>,
}

/// Target metadata carried alongside a coalesced group of messages.
pub(crate) struct IggyTarget {
    pub topic_id: Identifier,
    pub partitioning: Partitioning,
}

/// Single queued emit waiting to be flushed by the producer batcher.
pub struct PendingItem<M, T> {
    pub key: BatchKey,
    pub target: T,
    pub message: M,
    pub receipt: rt::sync::oneshot::Sender<Result<(), EventBusError>>,
}

/// Concrete item type used by [`IggyEventBus`](crate::IggyEventBus).
pub(crate) type PendingEmit = PendingItem<IggyMessage, IggyTarget>;

/// Lazily-started producer batcher slot stored inside `IggyInner`.
#[derive(Default)]
pub(crate) enum BatcherSlot {
    #[default]
    Idle,
    Running {
        tx: rt::sync::mpsc::Sender<PendingEmit>,
        done: Option<rt::JobHandle<()>>,
    },
    Closed,
}

impl BatcherSlot {
    /// Obtain a cloned sender, spawning the background batcher task on first
    /// use. Returns `EventBusError::Shutdown` once closed.
    pub(crate) fn sender(
        slot: &Mutex<Self>,
        client: &Arc<IggyClient>,
        stream_id: &Identifier,
    ) -> Result<rt::sync::mpsc::Sender<PendingEmit>, EventBusError> {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            Self::Running { tx, .. } => Ok(tx.clone()),
            Self::Closed => Err(EventBusError::Shutdown),
            Self::Idle => {
                let (tx, rx) = rt::sync::mpsc::channel(BATCHER_CHANNEL_CAPACITY);
                let client = client.clone();
                let stream_id = stream_id.clone();
                let handle = rt::spawn(run_batcher(
                    rx,
                    DEFAULT_MAX_BATCH_SIZE,
                    DEFAULT_LINGER,
                    move |target: IggyTarget, mut messages: Vec<IggyMessage>| {
                        let client = client.clone();
                        let stream_id = stream_id.clone();
                        async move {
                            client
                                .send_messages(
                                    &stream_id,
                                    &target.topic_id,
                                    &target.partitioning,
                                    &mut messages,
                                )
                                .await
                                .map_err(map_iggy_error)
                        }
                    },
                ));
                let cloned = tx.clone();
                *guard = Self::Running {
                    tx,
                    done: Some(handle),
                };
                Ok(cloned)
            }
        }
    }

    /// Close the batcher channel and wait up to `timeout` for all buffered
    /// messages to finish flushing.
    pub(crate) async fn close_and_drain(slot: &Mutex<Self>, timeout: Duration) {
        let done = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *guard, Self::Closed) {
                Self::Running { tx, done } => {
                    drop(tx);
                    done
                }
                Self::Idle | Self::Closed => None,
            }
        };

        if let Some(handle) = done
            && rt::timeout(timeout, handle).await.is_err()
        {
            tracing::warn!(
                ?timeout,
                "timed out waiting for Iggy producer batcher to drain during shutdown"
            );
        }
    }
}

struct CoalescedGroup<M, T> {
    key: BatchKey,
    target: T,
    messages: Vec<M>,
    receipts: Vec<rt::sync::oneshot::Sender<Result<(), EventBusError>>>,
}

/// Generic background producer batching loop.
///
/// Coalesces queued items that share the same `(topic, partition_key)` up to
/// `max_batch_size` or `linger` (whichever hits first), invokes `send_batch`
/// once per distinct group preserving FIFO order, and resolves every item's
/// receipt with the batch outcome. Drains all remaining queued items when the
/// sender side closes.
#[doc(hidden)]
pub async fn run_batcher<M, T, F, Fut>(
    mut rx: rt::sync::mpsc::Receiver<PendingItem<M, T>>,
    max_batch_size: usize,
    linger: Duration,
    mut send_batch: F,
) where
    M: Send + 'static,
    T: Send + 'static,
    F: FnMut(T, Vec<M>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), EventBusError>> + Send,
{
    let max_batch_size = max_batch_size.max(1);
    let mut batch: Vec<PendingItem<M, T>> = Vec::with_capacity(max_batch_size);

    loop {
        let Some(first) = rx.recv().await else {
            break;
        };
        batch.push(first);

        let mut closed = drain_ready(&mut rx, &mut batch, max_batch_size);

        if !closed && batch.len() < max_batch_size && !linger.is_zero() {
            let sleep = rt::sleep_until(rt::Instant::now() + linger);
            rt::pin!(sleep);
            while batch.len() < max_batch_size {
                rt::select! {
                    biased;
                    maybe_item = rx.recv() => {
                        match maybe_item {
                            Some(item) => {
                                batch.push(item);
                                if drain_ready(&mut rx, &mut batch, max_batch_size) {
                                    closed = true;
                                    break;
                                }
                            }
                            None => {
                                closed = true;
                                break;
                            }
                        }
                    }
                    _ = &mut sleep => {
                        break;
                    }
                }
            }
        }

        flush_batch(&mut batch, &mut send_batch).await;

        if closed {
            break;
        }
    }
}

/// Drain immediately available items from `rx` up to `max_batch_size`.
/// Returns `true` if the channel has been closed.
fn drain_ready<M, T>(
    rx: &mut rt::sync::mpsc::Receiver<PendingItem<M, T>>,
    batch: &mut Vec<PendingItem<M, T>>,
    max_batch_size: usize,
) -> bool {
    while batch.len() < max_batch_size {
        match rx.try_recv() {
            Ok(item) => batch.push(item),
            Err(rt::sync::mpsc::error::TryRecvError::Empty) => return false,
            Err(rt::sync::mpsc::error::TryRecvError::Disconnected) => return true,
        }
    }
    false
}

/// Partition `batch` by `(topic, partition_key)` in first-seen order and flush
/// each group with one `send_batch` call.
async fn flush_batch<M, T, F, Fut>(
    batch: &mut Vec<PendingItem<M, T>>,
    send_batch: &mut F,
) where
    F: FnMut(T, Vec<M>) -> Fut,
    Fut: Future<Output = Result<(), EventBusError>>,
{
    let mut groups: Vec<CoalescedGroup<M, T>> = Vec::new();
    for item in batch.drain(..) {
        if let Some(group) = groups.iter_mut().find(|g| g.key == item.key) {
            group.messages.push(item.message);
            group.receipts.push(item.receipt);
        } else {
            groups.push(CoalescedGroup {
                key: item.key,
                target: item.target,
                messages: vec![item.message],
                receipts: vec![item.receipt],
            });
        }
    }

    for group in groups {
        let outcome = send_batch(group.target, group.messages).await;
        for receipt in group.receipts {
            let _ = receipt.send(outcome.clone());
        }
    }
}
