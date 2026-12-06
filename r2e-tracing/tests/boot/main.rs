//! The boot forwarder: events emitted before `install` are buffered and
//! replayed through the real stack, spans straddling the install are safe,
//! and the interest cache is rebuilt on the switch.
//!
//! Its **own target**: the forwarder is the process-global subscriber. One
//! test drives the sequence, in order.

#[path = "../support/mod.rs"]
mod support;

use r2e_tracing::{
    boot_logs_captured, capture_boot_logs, install, installed, SpanEvents, TracingOptions,
};
use support::Capture;
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::Level;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

/// Records, by span name, every span call that reaches the real stack.
#[derive(Clone, Default)]
struct Spans(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl Spans {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    fn push(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }
}

fn name<S: tracing::Subscriber + for<'a> LookupSpan<'a>>(ctx: &Context<'_, S>, id: &Id) -> String {
    ctx.span(id).map(|s| s.name().to_owned()).unwrap_or_else(|| "?".into())
}

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Spans {
    fn on_new_span(&self, _attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let span = ctx.span(id).expect("just created");
        let parent = span.parent().map(|p| p.name().to_owned());
        self.push(format!("new {} parent={parent:?}", span.name()));
    }

    fn on_record(&self, id: &Id, _values: &Record<'_>, ctx: Context<'_, S>) {
        self.push(format!("record {}", name(&ctx, id)));
    }

    fn on_follows_from(&self, id: &Id, follows: &Id, ctx: Context<'_, S>) {
        self.push(format!("follows {} {}", name(&ctx, id), name(&ctx, follows)));
    }

    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        self.push(format!("enter {}", name(&ctx, id)));
    }

    fn on_exit(&self, id: &Id, ctx: Context<'_, S>) {
        self.push(format!("exit {}", name(&ctx, id)));
    }
}

fn debug_hit(n: u32) {
    tracing::debug!(target: "boot_test", n, "debug callsite");
}

#[test]
fn boot_logs_are_replayed_then_forwarded() {
    // SAFETY: single-threaded at this point — the only test of the binary,
    // before anything reads the environment. The boot filter follows
    // `RUST_LOG`; this scenario is about the default (INFO).
    unsafe { std::env::remove_var("RUST_LOG") };
    assert!(
        !boot_logs_captured(),
        "nothing captures before the first call"
    );
    let boot = capture_boot_logs();
    assert!(boot_logs_captured());

    tracing::info!(target: "boot_test", count = 3, who = "me", "first");
    tracing::debug!(target: "boot_test", "never buffered");
    tracing::warn!(target: "boot_test::inner", ok = true, "second");
    debug_hit(0);

    // A span entered before the install and left after it — what an
    // `#[instrument]`ed `App::build` does.
    let straddling = tracing::info_span!("straddling", phase = "build");
    let entered = straddling.clone().entered();
    tracing::error!(target: "boot_test", "inside the boot span");

    let seen = Capture::default();
    let spans = Spans::default();
    install(
        &TracingOptions::new("debug").with_span_events(SpanEvents::None),
        vec![seen.boxed(), Box::new(spans.clone())],
    )
    .expect("the forwarder is ours");
    assert!(!boot_logs_captured(), "the install ends the capture");
    assert!(installed().is_some());

    let replayed = seen.take();
    let summary: Vec<_> = replayed
        .iter()
        .map(|e| format!("{} {} {}", e.level, e.target, e.message()))
        .collect();
    assert_eq!(
        summary,
        [
            "INFO boot_test first",
            "WARN boot_test::inner second",
            "ERROR boot_test inside the boot span",
        ],
        "INFO and above, in order; DEBUG was never buffered"
    );
    assert_eq!(replayed[0].field("count"), Some("3"));
    assert_eq!(replayed[0].field("who"), Some("me"));
    assert_eq!(replayed[1].field("ok"), Some("true"));
    assert_eq!(replayed[1].level, Level::WARN);

    // Live from now on.
    tracing::info!(target: "boot_test", "live");
    let live = seen.take();
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].message(), "live");

    // The interest cache was rebuilt: `LevelFilter::current()` was INFO while
    // buffering, so a DEBUG callsite would stay off without the rebuild.
    assert!(tracing::enabled!(Level::DEBUG));
    assert_eq!(
        LevelFilter::current(),
        LevelFilter::DEBUG,
        "the max level is the installed stack's hint"
    );
    debug_hit(1);
    let debug = seen.take();
    assert_eq!(debug.len(), 1, "{debug:?}");
    assert_eq!(debug[0].field("n"), Some("1"));

    // The pre-install span: a child with it as explicit parent, a record, a
    // clone, exiting and closing it — none reaches the real registry, none
    // panics.
    let child = tracing::info_span!(parent: &straddling, "child");
    child.in_scope(|| tracing::info!(target: "boot_test", "in child"));
    assert_eq!(seen.take().len(), 1);
    straddling.record("phase", "served");
    straddling.in_scope(|| {});
    child.follows_from(&straddling);
    let again = straddling.clone();
    drop(entered);
    drop(again);

    // Reserved ids are reference-counted: one more handle, closed, leaves the
    // span alive; closing the last one ends it.
    let sid = straddling.id().expect("a reserved id");
    tracing::dispatcher::get_default(|d| {
        let extra = d.clone_span(&sid);
        assert!(!d.try_close(extra), "a handle is still open");
    });
    std::mem::forget(straddling);
    assert!(
        tracing::dispatcher::get_default(|d| d.try_close(sid.clone())),
        "the last handle closes the reserved span"
    );
    drop(child);

    // Nothing about the reserved span reached the real stack: only the
    // child, created after the install with the contextual parent instead.
    assert_eq!(
        spans.take(),
        ["new child parent=None", "enter child", "exit child"]
    );

    // Spans opened after the install work as usual: every span call is
    // forwarded, an explicit parent is kept.
    tracing::info_span!("after").in_scope(|| tracing::info!(target: "boot_test", "in after"));
    assert_eq!(seen.take().len(), 1);
    let parent = tracing::info_span!("parent");
    let kid = tracing::info_span!(parent: &parent, "kid", f = tracing::field::Empty);
    kid.record("f", 1);
    kid.follows_from(&parent);
    kid.in_scope(|| {});
    assert_eq!(
        spans.take(),
        [
            "new after parent=None",
            "enter after",
            "exit after",
            "new parent parent=None",
            "new kid parent=Some(\"parent\")",
            "record kid",
            "follows kid parent",
            "enter kid",
            "exit kid",
        ]
    );

    // `try_close` reports the real registry's answer.
    let solo = tracing::info_span!("solo");
    let solo_id = solo.id().expect("enabled");
    std::mem::forget(solo);
    tracing::dispatcher::get_default(|d| {
        let extra = d.clone_span(&solo_id);
        assert!(!d.try_close(extra), "a handle is still open");
        assert!(d.try_close(solo_id.clone()), "the last handle closes the span");
    });

    // Dropping the handle after the install writes nothing and changes
    // nothing.
    drop(boot);
    tracing::info!(target: "boot_test", "still live");
    assert_eq!(seen.take().len(), 1);
}
