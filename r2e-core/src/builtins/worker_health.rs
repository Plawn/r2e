//! Built-in [`WorkerHealth`] plugin: exposes sharded [`WorkerSet`] readiness
//! through [`HealthRegistry`].

use crate::builtins::health::{HealthIndicator, HealthRegistry, HealthStatus};
use crate::plugin::{Plugin, PluginBuildContext, PluginBuildError};
use crate::runtime::worker_set::{WorkerSet, WorkerState};

/// Readiness plugin that reports `Up` when every sharded worker in [`WorkerSet`]
/// is [`WorkerState::Serving`] (or when no workers were registered).
#[derive(Debug, Clone)]
pub struct WorkerHealth {
    name: String,
}

impl Default for WorkerHealth {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerHealth {
    /// Indicator named `"workers"`.
    pub fn new() -> Self {
        Self {
            name: "workers".to_string(),
        }
    }

    /// Override the indicator name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

impl Plugin for WorkerHealth {
    type Provided = ();
    type Deps = (WorkerSet, HealthRegistry);
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        (set, registry): Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        if !ctx.enabled() {
            return Ok(());
        }
        registry.register(WorkerReadiness {
            name: self.name,
            set,
        });
        Ok(())
    }
}

struct WorkerReadiness {
    name: String,
    set: WorkerSet,
}

impl HealthIndicator for WorkerReadiness {
    fn name(&self) -> &str {
        &self.name
    }

    async fn check(&self) -> HealthStatus {
        let not_serving: Vec<String> = self
            .set
            .snapshot()
            .into_iter()
            .filter(|w| w.state != WorkerState::Serving)
            .map(|w| match w.error {
                Some(e) => format!("worker {}: {} ({e})", w.id, w.state),
                None => format!("worker {}: {}", w.id, w.state),
            })
            .collect();
        if not_serving.is_empty() {
            HealthStatus::Up
        } else {
            HealthStatus::Down(not_serving.join(", "))
        }
    }
}
