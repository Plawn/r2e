//! `discard_boot_logs` (`tracing.enabled: false`): the buffer is dropped and
//! every callsite is off; a later install still turns logging on, without
//! replaying anything.
//!
//! Its **own target**: the forwarder is the process-global subscriber.

#[path = "../support/mod.rs"]
mod support;

use r2e_tracing::{
    boot_logs_captured, capture_boot_logs, discard_boot_logs, flush_boot_logs_to, install,
    installed, SpanEvents, TracingOptions,
};
use support::Capture;
use tracing::level_filters::LevelFilter;
use tracing::Level;

#[test]
fn discarded_boot_logs_are_gone_and_logging_is_off() {
    let boot = capture_boot_logs();
    tracing::info!(target: "disabled_test", "buffered then discarded");

    // A callsite registered while buffering, probed once disabled below.
    let meta = tracing::error_span!(target: "disabled_test", "probe")
        .metadata()
        .expect("enabled while buffering");

    discard_boot_logs();
    assert!(!boot_logs_captured(), "a discard ends the capture");
    assert_eq!(installed(), None);
    assert!(!tracing::enabled!(Level::ERROR));
    tracing::error!(target: "disabled_test", "dropped while disabled");
    // Each of the three gates says "off" on its own: the macros consult
    // them in turn, so one alone would hide another one's regression.
    assert_eq!(LevelFilter::current(), LevelFilter::OFF);
    tracing::dispatcher::get_default(|d| {
        assert!(!d.enabled(meta));
        assert!(d.register_callsite(meta).is_never());
    });

    let mut out = Vec::new();
    flush_boot_logs_to(&mut out);
    assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
    drop(boot);

    let seen = Capture::default();
    install(
        &TracingOptions::new("info").with_span_events(SpanEvents::None),
        vec![seen.boxed()],
    )
    .expect("install after discard is allowed");
    assert!(seen.take().is_empty(), "nothing replayed");

    tracing::info!(target: "disabled_test", "live");
    let live = seen.take();
    assert_eq!(live.len(), 1, "{live:?}");
}
