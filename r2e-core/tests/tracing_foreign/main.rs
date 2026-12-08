//! A foreign global subscriber installed before the builder wins: R2E's
//! install loses, the contributed layers are ignored (one WARN through the
//! foreign subscriber, naming who contributed them and what to do), and
//! `build_state()` still succeeds.
//!
//! The way out the WARN describes is exercised here too: the application
//! adds the layers to **its own** subscriber, where they work as they would
//! in R2E's (#1493).
//!
//! Its **own target**: the global subscriber is a one-shot process global.

use std::sync::{Arc, Mutex};

use r2e_core::plugin::{Plugin, PluginBuildContext, PluginBuildError, PluginSetupContext};
use r2e_core::{installed, AppBuilder, Suppress};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

/// Records `(level, message)` of every event that reaches the subscriber.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(tracing::Level, String)>>>);

impl Events {
    fn take(&self) -> Vec<(tracing::Level, String)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message.0));
    }
}

/// A plugin that, like `McpServer`, contributes two noise rules from `setup`.
struct NoisyDependency;

fn noisy_dependency_rules() -> Vec<Suppress> {
    vec![
        Suppress::error("noisy_dep", "benign drain error"),
        Suppress::error("noisy_dep", "benign close error"),
    ]
}

impl Plugin for NoisyDependency {
    type Provided = ();
    type Deps = ();
    type Config = ();
    type Controllers = ();

    fn setup(&mut self, ctx: &mut PluginSetupContext) {
        for rule in noisy_dependency_rules() {
            ctx.tracing_layer(rule);
        }
    }

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        _ctx: &mut PluginBuildContext,
    ) -> Result<(), PluginBuildError> {
        Ok(())
    }
}

#[r2e_core::test]
async fn a_foreign_subscriber_wins_and_the_build_succeeds() {
    // The application's own subscriber, installed before the builder — with
    // the plugin's rules added by hand, as the WARN below tells it to.
    let events = Events::default();
    tracing::subscriber::set_global_default(
        Registry::default()
            .with(events.clone())
            .with(noisy_dependency_rules()),
    )
    .expect("the foreign subscriber is first");

    let _state = AppBuilder::new()
        .tracing_layer(Suppress::error("t", "m"))
        .plugin(NoisyDependency)
        .build_state()
        .await;

    assert_eq!(installed(), None, "R2E's install lost to the foreign one");

    // One WARN: how many layers, who contributed them, and the two ways out.
    let warnings: Vec<String> = events
        .take()
        .into_iter()
        .filter(|(level, message)| {
            *level == tracing::Level::WARN && message.contains("tracing layer(s) ignored")
        })
        .map(|(_, message)| message)
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = &warnings[0];
    assert!(
        warning.starts_with("r2e: 3 tracing layer(s) ignored (app: 1, NoisyDependency: 2): "),
        "{warning}"
    );
    for expected in [
        "a layer cannot be added to an installed subscriber",
        "r2e::capture_boot_logs()",
        "add each contributor's layers to your own subscriber",
        "`tracing.enabled: false`",
    ] {
        assert!(warning.contains(expected), "missing {expected:?}: {warning}");
    }

    // The rules the application added to its own subscriber do their job
    // there: the benign events reach no layer, anything else still does.
    tracing::error!(target: "noisy_dep", "benign drain error");
    tracing::error!(target: "noisy_dep", "benign close error");
    tracing::error!(target: "noisy_dep", "a real failure");
    assert_eq!(
        events.take(),
        [(tracing::Level::ERROR, "a real failure".to_string())]
    );
}
