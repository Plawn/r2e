//! Async-runtime facade for r2e.
//!
//! # Purpose
//!
//! This crate centralises every direct `tokio::*` touchpoint in r2e so that
//! swapping the underlying runtime — or migrating to thread-per-core sharded
//! current-thread runtimes — is a change in one place instead of a hunt across
//! dozens of call sites.
//!
//! `r2e-rt` sits at the **bottom of the workspace dependency graph**: it depends
//! on `tokio`, `tokio-util` and `tokio-stream` and on no other r2e crate, so
//! every crate — `r2e-http` included, which sits *below* `r2e-core` — can go
//! through it. `r2e-core` re-exports it as `r2e_core::rt`, which is also what
//! `r2e::rt` resolves to.
//!
//! # What is in scope
//!
//! - Task spawning: [`spawn`], [`spawn_blocking`], [`spawn_ctl`] → [`JobHandle<T>`],
//!   [`yield_now`], [`in_runtime`]
//! - Control-plane handle: [`set_control_plane`], [`current_handle`]
//! - Time: [`sleep`], [`sleep_until`], [`timeout`], [`interval`], [`Instant`]
//! - Network: [`bind_tcp`], [`lookup_host`], [`TcpListener`], [`TcpStream`]
//! - Async I/O traits: the [`io`] module (`AsyncRead`/`AsyncWrite` + their
//!   extension traits)
//! - Signals: [`shutdown_signal`]
//! - Cancellation: [`CancelToken`], [`CancelDropGuard`], [`ShutdownToken`]
//!   (the injectable app-shutdown bean)
//! - Synchronisation: the [`sync`] module (`mpsc`, `oneshot`, `broadcast`,
//!   `watch`, `Mutex`, `RwLock`, `Notify`, `Semaphore`, `OnceCell`)
//! - Async control flow: [`select!`](select), [`pin!`](pin), [`join!`](join),
//!   [`JoinSet`]
//! - Task-local storage: [`task_local!`](task_local)
//! - Streams: the [`stream`] re-export of `tokio-stream`
//! - Runtime construction: [`RuntimeBuilder`], [`Runtime`], [`RuntimeHandle`],
//!   [`RuntimeId`], [`block_on`], [`block_in_place`]

mod cancel;
mod control_plane;
mod net;
mod runtime;
mod task;
mod time;

pub use cancel::{CancelDropGuard, CancelToken, ShutdownToken};
pub use control_plane::{control_plane_handle, current_handle, set_control_plane, spawn_ctl};
pub use net::{bind_tcp, lookup_host, shutdown_signal, TcpListener, TcpStream, UdpSocket};
pub use runtime::{block_on, Runtime, RuntimeBuilder, RuntimeHandle, RuntimeId};
pub use task::{
    block_in_place, in_runtime, spawn, spawn_blocking, spawn_local, yield_now, JobHandle,
    JoinError, JoinSet, LocalSet,
};
pub use time::{interval, sleep, sleep_until, timeout, Elapsed, Instant, Interval, MissedTickBehavior};

/// Async byte-stream traits and their extension methods.
///
/// Plain re-exports of `tokio::io`. The traits themselves are the de-facto
/// async I/O contract (`hyper`, `tonic`, `tokio-rustls` and friends are all
/// written against them), so wrapping them would buy a runtime swap nothing —
/// a swap rewrites this module's `pub use` lines, exactly like [`sync`].
pub mod io {
    pub use tokio::io::{
        duplex, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
        BufWriter,
    };
}

/// Async synchronisation primitives.
///
/// Plain re-exports of `tokio::sync`: their shape is runtime-neutral, but their
/// *identity* is tokio's, and re-exporting is what removes the `tokio::sync`
/// name from the workspace at zero cost. Wrapping them would buy nothing a
/// runtime swap could use — a swap rewrites this module's `pub use` lines.
pub mod sync {
    pub use tokio::sync::{broadcast, mpsc, oneshot, watch};
    pub use tokio::sync::{
        Mutex, MutexGuard, Notify, OnceCell, OwnedSemaphorePermit, RwLock, RwLockReadGuard,
        RwLockWriteGuard, Semaphore, TryAcquireError,
    };
}

// ── Async control-flow macros & streams ──────────────────────────────────────

pub use tokio::{join, pin, select, task_local};

/// The `tokio-stream` crate, re-exported so call sites name `r2e_rt::stream`
/// instead of `tokio_stream` (`StreamExt`, `wrappers::BroadcastStream`, …).
pub use tokio_stream as stream;
