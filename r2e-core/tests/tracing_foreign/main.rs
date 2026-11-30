//! A foreign global subscriber installed before the builder wins: R2E's
//! install loses, the contributed layers are ignored (one WARN through the
//! foreign subscriber), and `build_state()` still succeeds.
//!
//! Its **own target**: the global subscriber is a one-shot process global.

use std::sync::{Arc, Mutex};

use r2e_core::{installed, AppBuilder, Suppress};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

/// The foreign subscriber: records `"LEVEL message"` for R2E's install module.
#[derive(Clone, Default)]
struct Foreign(Arc<Mutex<Vec<String>>>);

impl<S: Subscriber> Layer<S> for Foreign {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                if f.name() == "message" {
                    self.0 = format!("{v:?}");
                }
            }
        }
        if event.metadata().target() != "r2e_core::runtime::tracing" {
            return;
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let line = format!("{} {}", event.metadata().level(), message.0);
        self.0.lock().unwrap().push(line);
    }
}

#[r2e_core::test]
async fn a_foreign_subscriber_wins_and_the_build_succeeds() {
    let foreign = Foreign::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(foreign.clone()))
        .expect("the foreign subscriber is first");

    let _state = AppBuilder::new()
        .tracing_layer(Suppress::error("t", "m"))
        .build_state()
        .await;

    assert_eq!(installed(), None, "R2E's install lost to the foreign one");
    assert_eq!(
        std::mem::take(&mut *foreign.0.lock().unwrap()),
        [
            "WARN r2e: 1 tracing layer(s) ignored: a subscriber was installed before the \
          builder; set `tracing.enabled: false` to silence"
        ]
    );

    // Nothing contributed, nothing to warn about.
    let _again = AppBuilder::new().build_state().await;
    assert!(foreign.0.lock().unwrap().is_empty());
}
