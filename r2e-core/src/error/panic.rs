//! Panic capture contract: [`PanicReport`], [`PanicOrigin`], [`PanicHook`],
//! [`PanicHookSlot`], and the [`report_caught_panic`] reporting seam shared by
//! every execution surface (HTTP catch-panic layer, executor pool, scheduler).

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

/// `tracing` target of the panic event.
pub const PANIC_TARGET: &str = "r2e::panic";

/// Message used when the unwind payload is neither `&str` nor `String`.
pub const UNKNOWN_PAYLOAD: &str = "<non-string panic payload>";

/// Label used by [`PanicReport::label`] for an executor job submitted without
/// a name (`submit`/`try_submit`/`submit_detached`, as opposed to
/// `#[async_exec]`, whose jobs carry the method name).
pub const UNNAMED_JOB_LABEL: &str = "<unnamed>";

/// Which execution surface a caught panic unwound out of.
///
/// Carried by every [`PanicReport`]: the same [`PanicHook`] observes HTTP
/// handlers, `#[scheduled]` ticks, and executor pool jobs, and this is how it
/// tells them apart (e.g. to label a per-origin counter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicOrigin<'a> {
    /// An HTTP request unwound: a handler, or a layer between the two
    /// catch-panic install slots. `route` is the matched route template
    /// (`/users/{id}`) when routing already happened, `None` otherwise.
    Http { route: Option<&'a str> },
    /// A `#[scheduled]` tick body panicked (inside the executor pool, which
    /// runs every tick). `task` is the scheduled task's name.
    Scheduled { task: &'a str },
    /// An executor pool job panicked: `#[async_exec]` (where `job` is the
    /// method name) or a direct `submit`/`try_submit`/`submit_detached`
    /// (`None`).
    Executor { job: Option<&'a str> },
}

/// What a [`PanicHook`] is told about a caught panic.
///
/// Deliberately minimal — a message and the [`PanicOrigin`] (which carries the
/// bounded route template / task name / job name). Enough to drive a
/// per-origin counter without freezing a wide API, and with nothing
/// request-borne in it: never a body, never a header, never a path parameter.
#[derive(Debug, Clone, Copy)]
pub struct PanicReport<'a> {
    message: &'a str,
    origin: PanicOrigin<'a>,
}

impl<'a> PanicReport<'a> {
    /// The panic message, downcast from the unwind payload.
    ///
    /// [`UNKNOWN_PAYLOAD`] when the payload was neither `&'static str` nor
    /// `String` (`panic_any` with a custom type).
    pub fn message(&self) -> &'a str {
        self.message
    }

    /// Which execution surface the panic unwound out of.
    pub fn origin(&self) -> PanicOrigin<'a> {
        self.origin
    }

    /// A bounded label for the panic's origin, whatever it is: the route
    /// template (or [`UNMATCHED_PATH_LABEL`](crate::http::labels::UNMATCHED_PATH_LABEL))
    /// for HTTP, the task name for a `#[scheduled]` tick, the job name (or
    /// [`UNNAMED_JOB_LABEL`]) for an executor job.
    ///
    /// Every value is bounded (templates, compile-time names), so it is safe
    /// as a metric label.
    pub fn label(&self) -> &'a str {
        match self.origin {
            PanicOrigin::Http { route } => {
                route.unwrap_or(crate::http::labels::UNMATCHED_PATH_LABEL)
            }
            PanicOrigin::Scheduled { task } => task,
            PanicOrigin::Executor { job } => job.unwrap_or(UNNAMED_JOB_LABEL),
        }
    }

    /// The matched route template (`/users/{id}`), when the panic came from
    /// the HTTP stack and routing already happened.
    ///
    /// `None` for every non-HTTP origin, for the outermost install slot
    /// (routing has not happened from its point of view), and for a request
    /// that matched no route.
    pub fn route(&self) -> Option<&'a str> {
        match self.origin {
            PanicOrigin::Http { route } => route,
            _ => None,
        }
    }

    /// [`route`](Self::route) as a bounded metric label: the template, or the
    /// same [`UNMATCHED_PATH_LABEL`](crate::http::labels::UNMATCHED_PATH_LABEL)
    /// the HTTP metrics use for unrouted requests — so a panic counter
    /// labelled with it lines up with the RED series.
    ///
    /// HTTP-oriented: a non-HTTP origin also answers `UNMATCHED_PATH_LABEL`
    /// here. A hook observing every origin wants [`label`](Self::label).
    pub fn route_label(&self) -> &'a str {
        self.route()
            .unwrap_or(crate::http::labels::UNMATCHED_PATH_LABEL)
    }
}

/// Application callback invoked once per caught panic — for HTTP, before the
/// 500 is built.
pub type PanicHook = Arc<dyn Fn(&PanicReport<'_>) + Send + Sync>;

/// The one place an app's [`PanicHook`] is stored: a shared, set-late slot.
///
/// Cheap to clone (one `Arc`); the read is a cold-path `RwLock` acquisition
/// that only ever happens on a caught panic.
#[derive(Clone, Default)]
pub struct PanicHookSlot {
    inner: Arc<std::sync::RwLock<Option<PanicHook>>>,
}

impl PanicHookSlot {
    /// Store the hook, replacing any previous one.
    #[doc(hidden)]
    pub fn set(&self, hook: PanicHook) {
        *self.inner.write().expect("PanicHookSlot poisoned") = Some(hook);
    }

    /// The hook currently registered, if any.
    pub fn get(&self) -> Option<PanicHook> {
        self.inner.read().expect("PanicHookSlot poisoned").clone()
    }
}

/// Downcast an unwind payload to its message.
pub fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.as_str()
    } else {
        UNKNOWN_PAYLOAD
    }
}

/// Emit the one [`PANIC_TARGET`] error line for a caught panic and run the
/// hook, contained — the reporting seam every catching surface goes through.
///
/// The HTTP layer calls it from inside its catch (request span current, so the
/// event inherits `request_id` / `route`); the executor pool calls it from the
/// panicking job's task before resuming the unwind into its `JoinError`.
#[doc(hidden)]
pub fn report_caught_panic(
    payload: &(dyn Any + Send),
    origin: PanicOrigin<'_>,
    hook: Option<&PanicHook>,
) {
    let report = PanicReport {
        message: panic_message(payload),
        origin,
    };

    // One arm per origin so each line carries its natural field name (`route`
    // / `task` / `job`) — log pipelines filter on the field, not on `label`.
    match report.origin {
        PanicOrigin::Http { .. } => tracing::error!(
            target: PANIC_TARGET,
            panic_message = %report.message,
            route = report.label(),
            "handler panicked; responding 500"
        ),
        PanicOrigin::Scheduled { task } => tracing::error!(
            target: PANIC_TARGET,
            panic_message = %report.message,
            task,
            "scheduled tick panicked"
        ),
        PanicOrigin::Executor { .. } => tracing::error!(
            target: PANIC_TARGET,
            panic_message = %report.message,
            job = report.label(),
            "executor job panicked"
        ),
    }

    if let Some(hook) = hook {
        // The hook is observability: it must never change the containment. Its
        // own panic is caught here (this path only runs on a panic, so the
        // extra `catch_unwind` costs nothing on the hot path) and logged, and
        // the surface's behavior is unchanged — for HTTP the 500 goes out as
        // is; otherwise it would unwind into the outermost net, which reports
        // it as a routeless second panic.
        if let Err(hook_payload) = std::panic::catch_unwind(AssertUnwindSafe(|| hook(&report))) {
            match report.origin {
                PanicOrigin::Http { .. } => tracing::error!(
                    target: PANIC_TARGET,
                    panic_message = panic_message(hook_payload.as_ref()),
                    route = report.label(),
                    "on_panic hook panicked; response unchanged"
                ),
                PanicOrigin::Scheduled { task } => tracing::error!(
                    target: PANIC_TARGET,
                    panic_message = panic_message(hook_payload.as_ref()),
                    task,
                    "on_panic hook panicked"
                ),
                PanicOrigin::Executor { .. } => tracing::error!(
                    target: PANIC_TARGET,
                    panic_message = panic_message(hook_payload.as_ref()),
                    job = report.label(),
                    "on_panic hook panicked"
                ),
            }
        }
    }
}
