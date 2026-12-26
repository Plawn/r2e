use crate::beans::BeanRegistry;
use crate::config::{validate_section, ConfigError, ConfigProperties, MissingKeyError, R2eConfig};
use crate::type_list::TNil;

/// Trait for configuration types that can be passed to `AppBuilder::load_config::<C>()`.
///
/// Implemented for `()` (raw config only) and for any `T: ConfigProperties`
/// (loads and validates the typed config, registers it and its nested
/// `#[config(section)]` children as beans in the [`BeanRegistry`]).
pub trait LoadableConfig: Clone + Send + Sync + 'static {
    /// Type-level list of nested `#[config(section)]` bean types registered by `register()`.
    ///
    /// For `()`, this is `TNil`. For `T: ConfigProperties`, this is `T::Children`.
    type Children;

    /// Collect **every** missing required key across the config struct and all
    /// its nested `#[config(section)]` children.
    ///
    /// Unlike [`ConfigProperties::from_config`], which short-circuits on the
    /// *first* `NotFound`, `load_config` runs this walk first and records the
    /// whole report as
    /// [`BeanError::MissingConfigKeys`](crate::beans::BeanError::MissingConfigKeys)
    /// — the same aggregated form a controller's `#[config]` declarations get.
    ///
    /// An empty vec means the section binds.
    fn validate(config: &R2eConfig) -> Vec<MissingKeyError>;

    /// Optionally register additional beans derived from the config.
    fn register(config: &R2eConfig, registry: &mut BeanRegistry) -> Result<(), ConfigError>;
}

impl LoadableConfig for () {
    type Children = TNil;

    fn validate(_config: &R2eConfig) -> Vec<MissingKeyError> {
        Vec::new()
    }

    fn register(_config: &R2eConfig, registry: &mut BeanRegistry) -> Result<(), ConfigError> {
        // `load_config::<C>()` unconditionally pushes `C` onto the
        // compile-time provision list, so the unit slot must exist in the
        // registry or `build_state()` fails with "Bean of type `()` not found".
        registry.provide(());
        Ok(())
    }
}

impl<T: ConfigProperties + Clone + Send + Sync + 'static> LoadableConfig for T {
    type Children = T::Children;

    fn validate(config: &R2eConfig) -> Vec<MissingKeyError> {
        validate_section::<T>(config, None)
    }

    fn register(config: &R2eConfig, registry: &mut BeanRegistry) -> Result<(), ConfigError> {
        let typed = T::from_config(config, None)?;
        // The typed struct and every nested `#[config(section)]` child are
        // rebuilt from the fresh config by each `load_config`, so they must be
        // exempt from the dev-reload pinning of provided values — otherwise a
        // section edit stays invisible for the whole dev session.
        registry.config_derived_scope(move |registry| {
            typed.register_children(registry);
            registry.provide(typed);
        });
        Ok(())
    }
}
