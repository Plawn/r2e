//! NoState (pre-state) phase of [`AppBuilder`]: bean/producer registration,
//! config loading, plugin installation, and the `build_state` transition.

use super::*;

// ── NoState phase (pre-state) ───────────────────────────────────────────────

impl AppBuilder<NoState, BuiltinProvisions, TNil, TNil> {
    /// Create a new builder in the pre-state phase.
    ///
    /// Not quite empty: R2E seeds the graph with the one bean only the builder
    /// can mint, the [`ShutdownToken`](crate::rt::ShutdownToken) — see
    /// [`BuiltinProvisions`].
    pub fn new() -> Self {
        let mut builder = Self {
            shared: BuilderConfig {
                config: None,
                custom_layers: Vec::new(),
                router_wraps: Vec::new(),
                bean_registry: BeanRegistry::new(),
                deferred_actions: Vec::new(),
                plugin_data: HashMap::new(),
                routes_effects: Vec::new(),
                fallback_origin: None,
                normalize_path: false,
                panic_hook: Default::default(),
                dev_reload_applied: false,
                shutdown_grace_period: None,
                drain_timeout: None,
                active_profile: "default".to_string(),
                forced_profile: None,
                per_worker_services: Vec::new(),
                config_file: None,
                config_overrides: Vec::new(),
                preloaded_config: None,
                config_providers: Vec::new(),
                secret_providers: Vec::new(),
                pinned_secret_prefixes: std::collections::HashSet::new(),
                secret_refresh_cooldown: Duration::ZERO,
                pending_config: None,
                live_config: None,
                stop_handle: None,
                bean_disposers: Vec::new(),
                deferred_boot_error: None,
                endpoint_cores: Default::default(),
                tracing_layers: Vec::new(),
                tracing_layer_sources: Vec::new(),
            },
            state: NoState,
            bean_context: Arc::new(crate::beans::BeanContext::empty()),
            routes: Vec::new(),
            startup_hooks: Vec::new(),
            shutdown_hooks: Vec::new(),
            drain_hooks: Vec::new(),
            meta_registry: MetaRegistry::new(),
            meta_consumers: Vec::new(),
            consumer_registrations: Vec::new(),
            post_construct_registrations: Vec::new(),
            on_start_hooks: Vec::new(),
            serve_hooks: Vec::new(),
            plugin_shutdown_hooks: Vec::new(),
            plugin_async_shutdown_hooks: Vec::new(),
            plugin_post_drain_async_hooks: Vec::new(),
            controller_disposers: Vec::new(),
            _provided: PhantomData,
            _required: PhantomData,
            _modules: PhantomData,
        };

        // Framework-provided bean, deliberately deposited straight into the
        // registry rather than through `.provide()`: that would push
        // `WsSessions` onto the type-level provision list `P`, i.e. into the
        // app's state HList, for a value only generated `#[ws]` code reads —
        // and it reads it from the `BeanContext` at registration time, not
        // from the state. See `builder::ws_sessions`.
        #[cfg(feature = "ws")]
        builder
            .shared
            .bean_registry
            .provide(super::WsSessions::default());

        // The injectable app shutdown signal. Unlike `WsSessions` this IS on
        // the provision list `P` (see `BuiltinProvisions`): apps inject it, so
        // it must satisfy `Contains` like any other bean.
        //
        // A CHILD of the app shutdown root, get-or-inserted here so that the
        // root exists before anything else asks for it — `register_service`
        // and `PreparedApp::run()` both go through the same memoized
        // `plugin_data` entry, so the bean is on the very lineage `run()`
        // cancels at drain (and that its drop guard fires on the uncontrolled
        // exits). A child, not the root itself, so that user code cancelling
        // its own scope cannot take the application down with it.
        let shutdown = crate::rt::ShutdownToken::from_token(
            shutdown_root(&mut builder.shared.plugin_data).child_token(),
        );
        builder.shared.bean_registry.provide(shutdown);

        // Share the app's panic-hook slot with the registry so plugin `build`
        // contexts can hand it to panic-catching surfaces (the executor pool).
        // Cloning shares the inner slot: `on_panic` on the builder is seen by
        // everything the registry handed it to, whenever it is called.
        builder
            .shared
            .bean_registry
            .set_panic_hook_slot(builder.shared.panic_hook.clone());

        builder
    }
}

impl<P, R, Mods> AppBuilder<NoState, P, R, Mods> {
    /// Mutable access to the bean registry (for internal use by the blanket
    /// `Plugin` impl to deposit a plugin's provided beans).
    pub(crate) fn bean_registry_mut(&mut self) -> &mut BeanRegistry {
        &mut self.shared.bean_registry
    }

    /// Append layers a plugin's `setup` contributed through
    /// [`PluginSetupContext::tracing_layer`](crate::plugin::PluginSetupContext::tracing_layer).
    /// `plugin` is the contributor's short name, reported if the layers end
    /// up dropped (a subscriber installed before the builder).
    pub(crate) fn push_tracing_layers(
        &mut self,
        plugin: &'static str,
        layers: Vec<r2e_tracing::BoxedLayer>,
    ) {
        self.shared
            .tracing_layer_sources
            .extend(std::iter::repeat_n(plugin, layers.len()));
        self.shared.tracing_layers.extend(layers);
    }

    /// Contribute a [`Layer`](r2e_tracing::tracing_subscriber::Layer) to the
    /// process-global `tracing` subscriber.
    ///
    /// The subscriber is installed **once**, by
    /// [`build_state()`](Self::build_state), from the `tracing:` section of
    /// the loaded configuration ([`TracingConfig`](crate::TracingConfig)) and
    /// every layer contributed here or by a plugin's `setup`
    /// ([`PluginSetupContext::tracing_layer`](crate::plugin::PluginSetupContext::tracing_layer)),
    /// in contribution order, before R2E's console layer, under the global
    /// filter:
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .load_config::<()>()
    ///     .tracing_layer(Suppress::error("noisy_crate", "known benign error"))
    ///     .tracing_layer(my_custom_console) // with `tracing.console: false`
    ///     .build_state()
    ///     .await
    /// ```
    ///
    /// Ignored when `tracing.enabled` is `false`, when R2E already installed
    /// the subscriber in this process (one DEBUG line), or when another global
    /// subscriber was set first (one WARN line naming the contributors and
    /// the two ways out). A layer cannot be added to a subscriber that is
    /// already installed: an app that keeps its own adds the layers to it
    /// itself.
    pub fn tracing_layer<L>(mut self, layer: L) -> Self
    where
        L: r2e_tracing::tracing_subscriber::Layer<r2e_tracing::tracing_subscriber::Registry>
            + Send
            + Sync
            + 'static,
    {
        self.shared.tracing_layers.push(Box::new(layer));
        self.shared.tracing_layer_sources.push("app");
        self
    }

    /// Reconstruct the builder with updated type-level tracking parameters.
    ///
    /// Since `P` and `R` are phantom types used only for compile-time bean graph
    /// validation, this is a zero-cost conversion that just changes the markers.
    /// The pending-module list `Mods` is preserved.
    #[doc(hidden)]
    pub fn with_updated_types<NewP, NewR>(self) -> AppBuilder<NoState, NewP, NewR, Mods> {
        self.with_updated_types_full()
    }

    /// [`with_updated_types`](Self::with_updated_types), but also rewriting
    /// the pending-module list. Internal — `register_module` and plugins that
    /// ship controllers are what grow `Mods`.
    pub(crate) fn with_updated_types_full<NewP, NewR, NewMods>(
        self,
    ) -> AppBuilder<NoState, NewP, NewR, NewMods> {
        AppBuilder {
            shared: self.shared,
            state: NoState,
            bean_context: self.bean_context,
            routes: self.routes,
            startup_hooks: self.startup_hooks,
            shutdown_hooks: self.shutdown_hooks,
            drain_hooks: self.drain_hooks,
            meta_registry: self.meta_registry,
            meta_consumers: self.meta_consumers,
            consumer_registrations: self.consumer_registrations,
            post_construct_registrations: self.post_construct_registrations,
            on_start_hooks: self.on_start_hooks,
            serve_hooks: self.serve_hooks,
            plugin_shutdown_hooks: self.plugin_shutdown_hooks,
            plugin_async_shutdown_hooks: self.plugin_async_shutdown_hooks,
            plugin_post_drain_async_hooks: self.plugin_post_drain_async_hooks,
            controller_disposers: self.controller_disposers,
            _provided: PhantomData,
            _required: PhantomData,
            _modules: PhantomData,
        }
    }

    /// Provide a pre-built bean instance.
    ///
    /// The instance will be available in the [`BeanContext`](crate::beans::BeanContext)
    /// for beans that depend on type `B`, and will be pulled into the state
    /// struct when [`build_state`](Self::build_state) is called.
    pub fn provide<B: Clone + Send + Sync + 'static>(
        mut self,
        bean: B,
    ) -> AppBuilder<NoState, TCons<B, P>, R, Mods> {
        self.shared.bean_registry.provide(bean);
        self.with_updated_types()
    }

    /// Install the application-level error envelope `E`.
    ///
    /// Every route whose return type declares no envelope (an infallible
    /// handler, or a `Result<T, E2>` whose `E2` is not `From<Rejection> +
    /// ErrorSchema`) projects its request failures — extractor rejections,
    /// identity, guards, validation, managed resources — through `E` instead
    /// of the default [`HttpError`](crate::HttpError). So do the framework's
    /// own responses: the catch-panic 500, the router's 404 (unless the app
    /// installed a fallback of its own) and 405, and the `Json` extractor's
    /// 413 — like a JAX-RS `ExceptionMapper`, one mapping for the whole app.
    ///
    /// Provides an [`ErrorProjector`](crate::ErrorProjector) bean: it appears
    /// in the state like any provided bean and may be injected. One per
    /// application; the last call wins.
    pub fn error_projection<E>(self) -> AppBuilder<NoState, TCons<crate::ErrorProjector, P>, R, Mods>
    where
        E: From<crate::Rejection> + crate::http::response::IntoHttpResponse + crate::ErrorSchema + 'static,
    {
        self.provide(crate::ErrorProjector::of::<E>())
    }

    /// Provide every field of a bundle in one call — the
    /// [`App::Env`](crate::App::Env) shortcut.
    ///
    /// Equivalent to writing one [`provide`](Self::provide) per field, in field
    /// order: the compile-time provision list `P` grows exactly as the
    /// hand-written chain would grow it, and each field type must be
    /// `Clone + Send + Sync + 'static` like any provided bean.
    ///
    /// One field may be an [`R2eConfig`](crate::config::R2eConfig); it is
    /// applied as [`override_config`](Self::override_config) rather than
    /// provided as a bean, which is why `provide_all` must run **before**
    /// [`load_config`](Self::load_config) when the bundle carries one.
    ///
    /// ```ignore
    /// #[derive(ProvideBundle)]
    /// struct AppEnv { config: R2eConfig, pool: DbPool, s3: S3Client }
    ///
    /// async fn build(b: AppBuilder, env: AppEnv) -> Result<impl BootableApp, BootError> {
    ///     Ok(b.provide_all(env)
    ///         .load_config::<Settings>()
    ///         .try_build_state().await?)
    /// }
    /// ```
    pub fn provide_all<B>(self, bundle: B) -> AppBuilder<NoState, B::OutP, R, Mods>
    where
        B: crate::di::bundle::ProvideBundle<P, R, Mods>,
    {
        bundle.provide_into(self)
    }

    /// Provide a **typed config struct** already in hand, registering its
    /// `#[config(section)]` children exactly as
    /// [`load_config`](Self::load_config) would.
    ///
    /// [`provide`](Self::provide) puts the struct itself in the graph and
    /// stops there: a nested `#[config(section)] db: DatabaseSettings` field
    /// stays invisible, so a controller or bean injecting `DatabaseSettings`
    /// does not resolve and the app has to hand-write a producer per child.
    /// `provide_config` runs
    /// [`ConfigProperties::register_children`](crate::config::ConfigProperties::register_children)
    /// as well, so the parent **and** every (recursively) nested section land
    /// in the graph — the same set `load_config::<C>()` provides, minus the
    /// disk read, the [`R2eConfig`](crate::config::R2eConfig) bean and the
    /// live-config registry.
    ///
    /// It is the test/embedding counterpart of `load_config`: build the
    /// settings in code (or `Default::default()`), hand them over, and inject
    /// the sections as usual.
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .provide_config(AppSettings { db: DatabaseSettings { url: ":memory:".into() }, .. })
    ///     .register::<UserController>()   // #[inject] db: DatabaseSettings
    ///     .build_state().await
    /// ```
    ///
    /// The value is pinned like any [`provide`](Self::provide)d bean: unlike
    /// `load_config`, nothing rebuilds it from `R2eConfig` on a dev-reload
    /// cycle.
    #[allow(clippy::type_complexity)] // type-level HList result; an alias would only move it
    pub fn provide_config<C>(
        mut self,
        settings: C,
    ) -> AppBuilder<NoState, TCons<C, <C::Children as TAppend<P>>::Output>, R, Mods>
    where
        C: crate::config::ConfigProperties + Clone + Send + Sync + 'static,
        C::Children: TAppend<P>,
    {
        settings.register_children(&mut self.shared.bean_registry);
        self.shared.bean_registry.provide(settings);
        self.with_updated_types()
    }

    /// Declare a **worker-local** bean: exactly one `T` per sharded worker,
    /// built by `factory` on the worker thread before it accepts traffic and
    /// dropped there at shutdown.
    ///
    /// The handle [`WorkerLocal<T>`] becomes an app-scoped bean (injectable
    /// with `#[inject]`), while the `T` instances never leave their worker:
    /// `T` needs neither `Send` nor `Sync`, and reading it off-worker panics
    /// with the worker/thread it was asked from. Requires the sharded
    /// strategy (`server.workers`), like
    /// [`per_worker_service`](Self::per_worker_service).
    ///
    /// ```ignore
    /// let app = AppBuilder::new()
    ///     .worker_local(|_worker| async { Ok(RefCell::new(ShardState::default())) })
    ///     .register::<ShardController>()   // #[inject] state: WorkerLocal<RefCell<ShardState>>
    ///     .build_state().await?;
    /// ```
    pub fn worker_local<T, F, Fut>(
        self,
        factory: F,
    ) -> AppBuilder<NoState, TCons<crate::runtime::worker_local::WorkerLocal<T>, P>, R, Mods>
    where
        T: 'static,
        F: Fn(crate::runtime::worker::WorkerContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<T, crate::runtime::worker::BoxError>> + 'static,
    {
        let local = crate::runtime::worker_local::WorkerLocal::new(factory);
        let installer = local.clone();
        self.per_worker_service(move |ctx| {
            let installer = installer.clone();
            async move { installer.install(ctx).await }
        })
        .provide(local)
    }

    /// Provide a pre-built bean **and** run its
    /// [`PostConstruct`](crate::PostConstruct) hook once the graph is resolved.
    ///
    /// Like [`provide`](Self::provide), but the value opts into the same
    /// lifecycle as a factory bean's `#[post_construct]`: the hook fires during
    /// [`build_state`](Self::build_state), **after** every factory-bean
    /// post-construct, and a failure surfaces as the same
    /// [`BeanError::PostConstruct`](crate::BeanError::PostConstruct). The hook
    /// reads the bean by type from the resolved graph, so a pinned test override
    /// is the value it runs against.
    pub fn provide_with_post_construct<B: Clone + Send + Sync + 'static + crate::PostConstruct>(
        mut self,
        bean: B,
    ) -> AppBuilder<NoState, TCons<B, P>, R, Mods> {
        self.shared.bean_registry.provide(bean);
        self.shared
            .bean_registry
            .register_provided_post_construct::<B>();
        self.with_updated_types()
    }

    /// Provide a pre-built bean **and** register its
    /// [`PreDestroy`](crate::PreDestroy) disposal hook.
    ///
    /// The hook runs during graceful shutdown, as part of the async
    /// shutdown-hook phase, after plugin shutdown hooks and in reverse
    /// registration order relative to other bean disposers. It reads the bean by
    /// type from the resolved graph (override-aware).
    pub fn provide_with_pre_destroy<B: Clone + Send + Sync + 'static + crate::PreDestroy>(
        mut self,
        bean: B,
    ) -> AppBuilder<NoState, TCons<B, P>, R, Mods> {
        self.shared.bean_registry.provide(bean);
        self.shared.bean_registry.register_pre_destroy::<B>();
        self.with_updated_types()
    }

    /// Register a bean, async bean, or producer for automatic construction.
    ///
    /// Unified entry point over the three registration kinds. The type must
    /// implement [`Registrable`], which is emitted automatically by `#[bean]`,
    /// `#[derive(Bean)]`, and `#[producer]`:
    ///
    /// - `#[bean]` (sync) / `#[derive(Bean)]` register a sync bean.
    /// - `#[bean]` (async) registers an async bean, awaited during
    ///   [`build_state`](Self::build_state).
    /// - `#[producer]` registers the producer's output type (not the producer
    ///   struct) in the provision list.
    ///
    /// The provided type (`T::Provided`) is tracked in the compile-time
    /// provision list and its dependencies (`T::Deps`) are prepended to the
    /// requirement list.
    pub fn register<T: Registrable>(mut self) -> Registered<T::Provided, T::Deps, P, R, Mods>
    {
        T::register_into(&mut self.shared.bean_registry);
        self.with_updated_types()
    }

    /// Check whether a config key is truthy (a boolean `true`).
    ///
    /// Requires [`load_config`](Self::load_config) to have been called first.
    /// Combine it
    /// with [`when`](Self::when) for conditional assembly, or use it to compute
    /// the flag a `#[producer] -> Option<T>` keys off:
    ///
    /// ```ignore
    /// let b = AppBuilder::new().load_config::<AppConfig>();
    /// let enabled = b.config_flag("features.cache");
    /// b.provide(CacheEnabled(enabled)).register::<CacheProducer>()
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if no config has been loaded.
    pub fn config_flag(&self, key: &str) -> bool {
        self.shared
            .config
            .as_ref()
            .expect("config_flag requires config — call .load_config() first")
            .try_get::<bool>(key)
            .unwrap_or(false)
    }

    // ── Profile inspection ─────────────────────────────────────────────

    /// Returns the active profile name.
    ///
    /// Resolved (in priority order) from:
    /// 1. `R2E_PROFILE` environment variable
    /// 2. `r2e.profile` config key
    /// 3. `"default"` (fallback)
    ///
    /// The profile is set when [`load_config`](Self::load_config) is called.
    /// Before that, it is `"default"`.
    pub fn active_profile(&self) -> &str {
        &self.shared.active_profile
    }

    /// Returns `true` if the active profile matches `profile`.
    ///
    /// Convenience over [`active_profile`](Self::active_profile) for use with
    /// [`when`](Self::when) or to compute a flag a `#[producer] -> Option<T>`
    /// keys off.
    pub fn profile_is(&self, profile: &str) -> bool {
        self.shared.active_profile == profile
    }

    // ── Default bean registration (last-wins override) ─────────────────

    /// Register a default bean that a later registration can override.
    ///
    /// The bean IS added to the provision list (guaranteed to be present). A
    /// later [`register`](Self::register) of the same type silently replaces
    /// this registration (last-wins), without changing the provision list.
    pub fn with_default_bean<B: Bean>(mut self) -> Registered<B, B::Deps, P, R, Mods>
    {
        self.shared.bean_registry.register_default::<B>();
        self.with_updated_types()
    }

    /// Register a default async bean that can be overridden by alternatives.
    ///
    /// The bean IS added to the provision list (guaranteed to be present).
    pub fn with_default_async_bean<B: AsyncBean>(mut self) -> Registered<B, B::Deps, P, R, Mods>
    {
        self.shared.bean_registry.register_async_default::<B>();
        self.with_updated_types()
    }

    /// Register a default producer that can be overridden by alternatives.
    ///
    /// The producer's output IS added to the provision list (guaranteed to be present).
    pub fn with_default_producer<Pr: Producer>(
        mut self,
    ) -> Registered<Pr::Output, Pr::Deps, P, R, Mods>
    {
        self.shared.bean_registry.register_producer_default::<Pr>();
        self.with_updated_types()
    }

    /// Register a bean via factory closure with access to [`R2eConfig`](crate::config::R2eConfig).
    ///
    /// The closure receives a reference to the resolved config and returns
    /// a bean instance. Use this when you need programmatic construction
    /// based on configuration values.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .provide(config)
    ///     .with_bean_factory(|config: &R2eConfig| {
    ///         let url = config.get::<String>("redis.url").unwrap();
    ///         RedisClient::new(&url)
    ///     })
    ///     .build_state().await
    /// ```
    pub fn with_bean_factory<B, F>(
        mut self,
        factory: F,
    ) -> Registered<B, TCons<crate::config::R2eConfig, TNil>, P, R, Mods>
    where
        B: Clone + Send + Sync + 'static,
        F: FnOnce(&crate::config::R2eConfig) -> B + Send + 'static,
    {
        self.shared
            .bean_registry
            .provide_factory_with_config::<B, F>(factory);
        self.with_updated_types()
    }

    /// Load configuration and provide it to the builder.
    ///
    /// Combines loading, optional typed construction, and registration in one call:
    /// 1. Loads `application.yaml` (or the file set via
    ///    [`with_config_file`](Self::with_config_file)) + `.env` + env var
    ///    overlay — **unless** a config was stashed via
    ///    [`override_config`](Self::override_config), in which case that
    ///    in-memory config replaces the disk read.
    /// 2. If `C` implements [`ConfigProperties`](crate::config::ConfigProperties),
    ///    constructs the typed config and provides it as a bean
    /// 3. Stores the raw config + provides `R2eConfig` in the bean registry
    ///
    /// This is the ONLY registration point for config: it honors the profile,
    /// the `application-{profile}.yaml` overlay, and
    /// [`override_config_value`](Self::override_config_value) (drained *after*
    /// the base config, so it always wins — including over
    /// [`override_config`](Self::override_config)).
    ///
    /// # Errors
    ///
    /// A config failure — a missing/malformed requested file, a failing
    /// [`ConfigProvider`](crate::config::ConfigProvider), an unresolved
    /// `${...}` placeholder, a typed section that does not bind — cannot be
    /// returned here: this is a type-state transition in the middle of the
    /// builder chain. It is **recorded** instead, and the chain continues
    /// against an empty config;
    /// [`try_build_state`](Self::try_build_state) returns it (as
    /// [`BeanError::ConfigLoad`](crate::beans::BeanError::ConfigLoad), or
    /// [`BeanError::MissingConfigKeys`](crate::beans::BeanError::MissingConfigKeys)
    /// for a typed section that does not bind) before any bean is built, and
    /// `build_state()` panics with the same rendered message. First failure
    /// wins.
    ///
    /// The typed section is validated with
    /// [`LoadableConfig::validate`](crate::config::LoadableConfig::validate)
    /// *before* it is constructed, so the report lists **every** missing
    /// required key (its own and every nested `#[config(section)]`'s), plus
    /// type mismatches and `garde` violations — not just the first one
    /// `ConfigProperties::from_config` trips over.
    ///
    /// # Panics
    ///
    /// Panics only if both [`override_config`](Self::override_config) and
    /// [`with_config_file`](Self::with_config_file) were set (the file could
    /// not be honored — the pre-loaded config wins): that is a wiring bug in
    /// the builder chain, not an operational failure.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // Raw config only:
    /// AppBuilder::new()
    ///     .load_config::<()>()
    ///
    /// // With typed config struct:
    /// AppBuilder::new()
    ///     .load_config::<AppConfig>()
    /// ```
    pub fn load_config<C: crate::beans::LoadableConfig>(
        mut self,
    ) -> WithLoadedConfig<C, P, R, Mods>
    where
        C::Children: TAppend<P>,
    {
        let profile = self.shared.forced_profile.as_deref();
        let raw = match self.shared.preloaded_config.take() {
            // A pre-loaded config (override_config / dev-reload) replaces the
            // disk read entirely.
            Some(preloaded) => {
                assert!(
                    self.shared.config_file.is_none(),
                    "override_config() and with_config_file() are mutually exclusive: \
                     the pre-loaded config replaces the disk read, so the custom file \
                     would be silently ignored. Drop one of them."
                );
                preloaded.into_raw()
            }
            // An explicitly requested file must exist (load_raw_impl with
            // require_file = true); the default `application.yaml` is optional.
            None => match match self.shared.config_file.take() {
                Some(file) => crate::config::R2eConfig::load_raw_impl(&file, profile, true),
                None => crate::config::R2eConfig::load_raw_impl(
                    std::path::Path::new(crate::config::DEFAULT_CONFIG_FILE),
                    profile,
                    false,
                ),
            } {
                Ok(raw) => raw,
                Err(e) => {
                    self.shared
                        .record_boot_error(crate::beans::BeanError::ConfigLoad {
                            context: "Failed to load config",
                            source: Box::new(e),
                        });
                    crate::config::R2eConfig::empty().into_raw()
                }
            },
        };

        // Build a best-effort Phase-1 bootstrap preview so `r2e_config()`,
        // `config_flag()`, `active_profile()`, and `profile_is()` work
        // immediately after `load_config()`. Authoritative fail-fast bootstrap
        // + async provider initialization + secret resolution run in Phase 2
        // at the top of `try_build_state().await`.
        let deferred_prefixes: std::collections::HashSet<String> = self
            .shared
            .secret_providers
            .iter()
            .map(|p| p.prefix().to_string())
            .collect();
        let mut preview_values = raw.values.clone();
        let _ = crate::config::templates::resolve_bootstrap_values(
            &mut preview_values,
            &deferred_prefixes,
            true,
        );
        let mut preview = crate::config::R2eConfig::from_raw_parts(
            preview_values,
            Arc::new(raw.paths.clone()),
        );
        preview.apply_current_env_overlay();
        for (key, value) in &self.shared.config_overrides {
            preview.set(key, value.clone());
        }
        self.shared.active_profile =
            resolve_profile(self.shared.forced_profile.as_deref(), &preview);
        if self.shared.forced_profile.is_some()
            || self.shared.active_profile != crate::config::DEFAULT_PROFILE
        {
            preview.set(
                crate::config::PROFILE_KEY,
                crate::config::ConfigValue::String(self.shared.active_profile.clone()),
            );
        }
        self.shared.config = Some(preview);

        // Defer typed-section validation & registration to Phase 2 so it runs
        // against the final config (after async secret & config providers).
        let finalizer: ConfigFinalizer = Box::new(|config, bean_registry| {
            let section_errors = C::validate(config);
            if !section_errors.is_empty() {
                return Err(crate::beans::BeanError::MissingConfigKeys(
                    crate::config::ConfigValidationError {
                        errors: section_errors,
                    },
                ));
            }
            C::register(config, bean_registry).map_err(|e| crate::beans::BeanError::ConfigLoad {
                context: "Failed to construct typed config",
                source: Box::new(e),
            })
        });
        self.shared.pending_config = Some(PendingConfigLoad { raw, finalizer });

        self.with_updated_types()
    }

    /// Register an external [`ConfigProvider`](crate::config::ConfigProvider)
    /// executed asynchronously during Phase 2 (`try_build_state().await`).
    ///
    /// Order-independent with respect to [`load_config`](Self::load_config):
    /// calling this before or after `load_config()` behaves identically.
    pub fn with_config_provider<Pv: crate::config::ConfigProvider>(mut self, provider: Pv) -> Self {
        self.shared.config_providers.push(Arc::new(provider));
        self
    }

    /// Register an external [`SecretProvider`](crate::config::SecretProvider)
    /// owning `${<prefix>:<ref>}` placeholders.
    ///
    /// Runs in Phase 2 (`try_build_state().await`) with access to the Phase-1
    /// bootstrap config (`application.yaml` with `env:` and `file:` already
    /// resolved), so the provider can read its own connection settings directly
    /// from `application.yaml`. Order-independent with respect to
    /// [`load_config`](Self::load_config).
    ///
    /// If a test harness pinned this prefix earlier via
    /// [`override_secret_source`](Self::override_secret_source) or
    /// [`override_secret_provider`](Self::override_secret_provider), this call
    /// is silently ignored (first-wins override semantics, matching
    /// [`override_bean`](Self::override_bean)).
    pub fn with_secret_provider<Sp: crate::config::SecretProvider>(mut self, provider: Sp) -> Self {
        if self.shared.pinned_secret_prefixes.contains(provider.prefix()) {
            return self;
        }
        self.shared.secret_providers.push(Box::new(provider));
        self
    }

    /// Register an already-constructed [`SecretSource`](crate::config::SecretSource)
    /// under `prefix` (`${<prefix>:<ref>}`).
    ///
    /// Shorthand over [`with_secret_provider`](Self::with_secret_provider) when
    /// the source does not need to read bootstrap settings from `application.yaml`.
    pub fn with_secret_source<S: crate::config::SecretSource>(
        mut self,
        prefix: impl Into<String>,
        source: S,
    ) -> Self {
        let prefix = prefix.into();
        if self.shared.pinned_secret_prefixes.contains(&prefix) {
            return self;
        }
        let adapter = crate::config::secrets::StaticSecretSourceProvider::new(
            prefix,
            Arc::new(source),
        );
        self.shared.secret_providers.push(Box::new(adapter));
        self
    }

    /// Register a synchronous [`SecretResolver`](crate::config::SecretResolver)
    /// under `prefix` (`${<prefix>:<ref>}`).
    pub fn with_secret_resolver<Rs: crate::config::SecretResolver + 'static>(
        self,
        prefix: impl Into<String>,
        resolver: Rs,
    ) -> Self {
        let source = crate::config::secrets::SyncSecretResolverSource::new(resolver);
        self.with_secret_source(prefix, source)
    }

    /// Pin a [`SecretSource`](crate::config::SecretSource) for `prefix` with
    /// **first-wins** test-override semantics (the secret-provider peer of
    /// [`override_bean`](Self::override_bean) and
    /// [`override_config`](Self::override_config)).
    ///
    /// Any subsequent `.with_secret_provider(...)` / `.with_secret_source(...)`
    /// for the same prefix (e.g. inside `App::build`) is silently ignored,
    /// allowing `TestApp::boot_with::<MyApp>(|b| b.override_secret_source("infisical", fake))`
    /// to mock external vaults cleanly without network calls or duplicate-prefix errors.
    pub fn override_secret_source<S: crate::config::SecretSource>(
        mut self,
        prefix: impl Into<String>,
        source: S,
    ) -> Self {
        let prefix = prefix.into();
        if self.shared.pinned_secret_prefixes.insert(prefix.clone()) {
            self.shared
                .secret_providers
                .retain(|p| p.prefix() != prefix);
            let adapter = crate::config::secrets::StaticSecretSourceProvider::new(
                prefix,
                Arc::new(source),
            );
            self.shared.secret_providers.push(Box::new(adapter));
        }
        self
    }

    /// Pin a [`SecretProvider`](crate::config::SecretProvider) with
    /// **first-wins** test-override semantics. See
    /// [`override_secret_source`](Self::override_secret_source).
    pub fn override_secret_provider<Sp: crate::config::SecretProvider>(
        mut self,
        provider: Sp,
    ) -> Self {
        let prefix = provider.prefix().to_string();
        if self.shared.pinned_secret_prefixes.insert(prefix.clone()) {
            self.shared
                .secret_providers
                .retain(|p| p.prefix() != prefix);
            self.shared.secret_providers.push(Box::new(provider));
        }
        self
    }

    /// Set a minimum cooldown interval between on-demand refreshes
    /// (`LiveConfig::refresh` / `LiveConfigRegistry::refresh_secret`) of the
    /// same secret reference (default: `Duration::ZERO`, no cooldown; concurrent
    /// in-flight single-flight coalescing is always enabled).
    pub fn with_secret_refresh_cooldown(mut self, cooldown: Duration) -> Self {
        self.shared.secret_refresh_cooldown = cooldown;
        self
    }

    /// Phase 2 of configuration loading, executed asynchronously at the top of
    /// [`try_build_state`](Self::try_build_state).
    async fn finalize_config_async(&mut self) -> Result<(), crate::beans::BeanError> {
        assert!(
            self.shared.config.is_some()
                || (self.shared.secret_providers.is_empty()
                    && self.shared.config_providers.is_empty()),
            "with_secret_provider() / with_config_provider() was called but \
             load_config() was never called — add .load_config::<()>() (or a \
             typed variant) to the app assembly"
        );

        // If Phase 1 already recorded a file-load failure, keep it as the first
        // boot error and skip Phase 2.
        if self.shared.deferred_boot_error.is_some() {
            return Ok(());
        }

        let Some(pending) = self.shared.pending_config.take() else {
            return Ok(());
        };

        let secret_providers = std::mem::take(&mut self.shared.secret_providers);
        let mut deferred_prefixes: std::collections::HashSet<String> =
            std::collections::HashSet::with_capacity(secret_providers.len());
        for provider in &secret_providers {
            let prefix = provider.prefix();
            crate::config::secrets::validate_secret_prefix(prefix).map_err(|e| {
                crate::beans::BeanError::ConfigLoad {
                    context: "Invalid secret provider prefix",
                    source: Box::new(e),
                }
            })?;
            if !deferred_prefixes.insert(prefix.to_string()) {
                return Err(crate::beans::BeanError::ConfigLoad {
                    context: "Duplicate secret provider prefix",
                    source: Box::new(crate::config::ConfigError::Load(format!(
                        "Duplicate secret provider prefix '{prefix}'"
                    ))),
                });
            }
        }

        // Compute pinned keys (`R2E_*` env overlay + `override_config_value`).
        let mut pinned_keys: std::collections::HashSet<String> =
            crate::config::R2eConfig::current_env_overlay_keys()
                .into_iter()
                .collect();
        let overrides = std::mem::take(&mut self.shared.config_overrides);
        for (key, _) in &overrides {
            pinned_keys.insert(key.clone());
        }

        let paths = Arc::new(pending.raw.paths);
        let mut raw_unpinned = pending.raw.values;
        // Strip pinned keys before placeholder resolution so an overridden key's
        // YAML template (e.g. `${infisical:DB_PASS}`) is neither required nor
        // evaluated, and literal override strings are never expanded as templates.
        for key in &pinned_keys {
            raw_unpinned.remove(key);
        }

        // Phase 2a: strict bootstrap resolution on a CLONE so `raw_unpinned`
        // stays untouched for single-pass AST compilation in Phase 2c (prevents
        // double-interpolation from env vars and preserves `${file:...}` taint).
        let mut bootstrap_values = raw_unpinned.clone();
        crate::config::templates::resolve_bootstrap_values(
            &mut bootstrap_values,
            &deferred_prefixes,
            false,
        )
        .map_err(|e| crate::beans::BeanError::ConfigLoad {
            context: "Failed to resolve bootstrap config placeholders",
            source: Box::new(e),
        })?;

        let mut bootstrap =
            crate::config::R2eConfig::from_raw_parts(bootstrap_values, Arc::clone(&paths));
        bootstrap.apply_current_env_overlay();
        for (key, value) in &overrides {
            bootstrap.set(key, value.clone());
        }
        let provider_profile =
            resolve_profile(self.shared.forced_profile.as_deref(), &bootstrap);

        // Run async `ConfigProvider::load` BEFORE connecting secret providers so
        // any `${<prefix>:...}` placeholders injected by a `ConfigProvider` are
        // visible when scanning referenced prefixes.
        if !self.shared.config_providers.is_empty() {
            let mut working_cfg = bootstrap.clone();
            for provider in &self.shared.config_providers {
                provider
                    .load(
                        &mut working_cfg,
                        crate::config::ConfigProviderContext {
                            profile: &provider_profile,
                        },
                    )
                    .await
                    .map_err(|e| crate::beans::BeanError::ConfigLoad {
                        context: "Failed to load config provider",
                        source: Box::new(e),
                    })?;
            }
            // Merge only keys added or modified by `ConfigProvider::load` into
            // `raw_unpinned`, keeping untouched YAML entries raw.
            let boot_raw = bootstrap.clone().into_raw().values;
            let after_raw = working_cfg.into_raw().values;
            let value_fp = |v: Option<&crate::config::ConfigValue>| {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut h = DefaultHasher::new();
                v.hash(&mut h);
                h.finish()
            };
            for (k, v) in after_raw {
                if pinned_keys.contains(&k) {
                    continue;
                }
                if value_fp(boot_raw.get(&k)) != value_fp(Some(&v)) {
                    raw_unpinned.insert(k, v);
                }
            }
        }

        // Determine which registered secret prefixes are actually referenced.
        let referenced_prefixes = crate::config::templates::scan_referenced_prefixes(
            &raw_unpinned,
            &deferred_prefixes,
        );

        // Phase 2b: connect secret providers (async, with access to bootstrap config).
        // Skip providers that are neither referenced by any unpinned key, nor
        // configured via a YAML section `<prefix>.*`, nor pinned as test overrides
        // (lets tests overriding all secret keys boot without vault config).
        let pinned_secret_prefixes = std::mem::take(&mut self.shared.pinned_secret_prefixes);
        let mut connected_sources: HashMap<String, crate::config::templates::ConnectedSource> =
            HashMap::with_capacity(secret_providers.len());
        for provider in secret_providers {
            let prefix = provider.prefix().to_string();
            let supports_default = provider.supports_default();
            if !referenced_prefixes.contains(&prefix)
                && !bootstrap.has_prefix(&prefix)
                && !pinned_secret_prefixes.contains(&prefix)
            {
                tracing::debug!(
                    secret.prefix = %prefix,
                    "skipping secret provider build: no unpinned config references it and no '{prefix}.*' section is present"
                );
                continue;
            }
            let source = provider
                .build(crate::config::SecretProviderContext {
                    profile: &provider_profile,
                    bootstrap_config: &bootstrap,
                })
                .await
                .map_err(|e| crate::beans::BeanError::ConfigLoad {
                    context: "Failed to initialize secret provider",
                    source: Box::new(e),
                })?;
            connected_sources.insert(
                prefix,
                crate::config::templates::ConnectedSource {
                    supports_default,
                    source,
                },
            );
        }

        // Phase 2c: single-pass AST compilation & async batch secret resolution.
        let secret_graph = crate::config::templates::resolve_secrets_async(
            &mut raw_unpinned,
            &connected_sources,
        )
        .await
        .map_err(|e| crate::beans::BeanError::ConfigLoad {
            context: "Failed to resolve secret placeholders",
            source: Box::new(e),
        })?;

        // Re-apply highest-priority pins (`R2E_*` < `override_config_value`).
        let mut final_config =
            crate::config::R2eConfig::from_raw_parts(raw_unpinned, paths);
        final_config.apply_current_env_overlay();
        for (key, value) in overrides {
            final_config.set(&key, value);
        }

        self.shared.active_profile =
            resolve_profile(self.shared.forced_profile.as_deref(), &final_config);
        if self.shared.forced_profile.is_some()
            || self.shared.active_profile != crate::config::DEFAULT_PROFILE
        {
            final_config.set(
                crate::config::PROFILE_KEY,
                crate::config::ConfigValue::String(self.shared.active_profile.clone()),
            );
        }

        // Prepare watch entries before handing `secret_graph` to `LiveConfigRegistry`.
        let mut watch_sources: Vec<(
            String,
            Arc<dyn crate::config::SecretSource>,
            Vec<String>,
        )> = connected_sources
            .into_iter()
            .map(|(prefix, conn)| {
                let refs = secret_graph
                    .references_by_prefix
                    .get(&prefix)
                    .cloned()
                    .unwrap_or_default();
                (prefix, conn.source, refs)
            })
            .collect();
        watch_sources.sort_by(|a, b| a.0.cmp(&b.0));

        let has_any_providers =
            !self.shared.config_providers.is_empty() || !watch_sources.is_empty();
        let live = live_config_registry_for_cycle(
            &final_config,
            pinned_keys,
            secret_graph,
            self.shared.secret_refresh_cooldown,
        );
        if has_any_providers {
            live.mark_has_providers();
        }

        // Validate & register typed `LoadableConfig` against the final resolved config.
        (pending.finalizer)(&final_config, &mut self.shared.bean_registry)?;

        self.shared.config = Some(final_config.clone());
        let live_for_registry = live.clone();
        self.shared
            .bean_registry
            .config_derived_scope(move |registry| {
                registry.provide(final_config);
                registry.provide(live_for_registry);
            });
        self.shared.live_config = Some(live.clone());

        if !self.shared.config_providers.is_empty() {
            let providers = self.shared.config_providers.clone();
            let profile = self.shared.active_profile.clone();
            let live_for_cfg = live.clone();
            self.shared
                .deferred_actions
                .push(crate::plugin::DeferredAction::new(
                    "ConfigProviderWatch",
                    move |ctx| {
                        for provider in providers {
                            let live = live_for_cfg.clone();
                            let profile = profile.clone();
                            ctx.on_serve(move |serve_ctx| {
                                let watch_ctx = crate::config::ConfigWatchContext::new(
                                    profile,
                                    serve_ctx.shutdown_token(),
                                );
                                let sink = crate::config::ConfigUpdateSink::new(live);
                                serve_ctx.track_named(
                                    "live-config watch supervisor",
                                    crate::config::supervise_config_watch(
                                        provider, watch_ctx, sink,
                                    ),
                                );
                            });
                        }
                    },
                ));
        }

        if !watch_sources.is_empty() {
            let profile = self.shared.active_profile.clone();
            self.shared
                .deferred_actions
                .push(crate::plugin::DeferredAction::new(
                    "SecretProviderWatch",
                    move |ctx| {
                        for (prefix, source, refs) in watch_sources {
                            let live = live.clone();
                            let profile = profile.clone();
                            ctx.on_serve(move |serve_ctx| {
                                let watch_ctx = crate::config::SecretWatchContext::new(
                                    profile,
                                    prefix.clone(),
                                    refs,
                                    serve_ctx.shutdown_token(),
                                );
                                let sink = crate::config::SecretUpdateSink::new(prefix, live);
                                serve_ctx.track_named(
                                    "secret-provider watch supervisor",
                                    crate::config::supervise_secret_watch(source, watch_ctx, sink),
                                );
                            });
                        }
                    },
                ));
        }

        Ok(())
    }

    // ── Test-harness pre-configuration ─────────────────────────────────

    /// Pin a bean instance that wins over **any later** registration of the
    /// same type: subsequent `provide`/`register` calls for that type are
    /// silently ignored.
    ///
    /// This is the mock/test-double primitive. A test harness applies its
    /// overrides *before* the application's `App::build` runs, and the app's
    /// own registration of the real bean becomes a no-op — the pinned instance
    /// fills the provision slot instead:
    ///
    /// ```ignore
    /// TestApp::boot_with::<MyApp>(|b| b.override_bean(FakeMailer::new())).await
    /// ```
    ///
    /// The pinned value does not extend the compile-time provision list `P`:
    /// presence is still guaranteed by the app's own registration, only the
    /// value is substituted. Pinning a type the app never registers simply
    /// adds an unused instance.
    pub fn override_bean<B: Clone + Send + Sync + 'static>(mut self, value: B) -> Self {
        self.shared.bean_registry.pin_provide(value);
        self
    }

    /// Like [`override_bean`](Self::override_bean), but ALSO decorates the
    /// pinned instance: its interceptor chains are built from the resolved
    /// graph at `build_state()` and its decorator slot is filled.
    ///
    /// Plain `override_bean` skips **all** of the bean's registration hooks, so
    /// a pinned instance runs undecorated (its `#[intercept]` sites never
    /// fire). This sibling re-enables **decoration only**: it queues the
    /// deco-fill hook via
    /// [`register_deco_fill`](crate::beans::BeanRegistry::register_deco_fill)
    /// (TypeId-deduped, run once against the final graph). Everything else the
    /// pin skips stays skipped — the bean's `#[scheduled]` tasks are still NOT
    /// collected and its `#[post_construct]` / `#[on_start]` still do NOT run.
    ///
    /// ```ignore
    /// TestApp::boot_with::<MyApp>(|b| {
    ///     b.override_bean_decorated(CleanupService::new(stub_pool))
    /// }).await
    /// ```
    pub fn override_bean_decorated<B: crate::decorators::decorator::BeanDecoFill + Clone>(
        mut self,
        value: B,
    ) -> Self {
        self.shared.bean_registry.pin_provide(value);
        self.shared.bean_registry.register_deco_fill::<B>();
        self
    }

    /// Supply a pre-loaded [`R2eConfig`](crate::config::R2eConfig) that
    /// [`load_config`](Self::load_config) consumes **in place of** its disk
    /// read.
    ///
    /// This only stashes the config — it registers nothing on its own.
    /// `load_config` remains the sole registration point (it honors the
    /// profile, the `application-{profile}.yaml` overlay, and
    /// [`override_config_value`](Self::override_config_value)); this method just
    /// replaces where the base config comes from. So an app that calls
    /// `override_config` **must** still call `load_config` (any variant,
    /// e.g. `.load_config::<()>()`), otherwise the config is silently ignored —
    /// [`build_state`](Self::build_state) panics to catch that mistake.
    ///
    /// It exists for test harnesses that build an in-memory config (the
    /// full-config sibling of [`override_config_value`](Self::override_config_value)).
    ///
    /// [`override_config_value`](Self::override_config_value) still wins over
    /// this config regardless of call order (its overrides are drained after
    /// the base config in `load_config`). Combining it with
    /// [`with_config_file`](Self::with_config_file) panics in `load_config` —
    /// the file could not be honored.
    ///
    /// # Panics
    ///
    /// Panics if config was already loaded (`override_config` after
    /// `load_config` could never be consumed — call it earlier in the chain).
    pub fn override_config(mut self, config: crate::config::R2eConfig) -> Self {
        assert!(
            self.shared.config.is_none(),
            "override_config() was called after load_config() — the pre-loaded \
             config would never be consumed. Move override_config() before \
             load_config() in the builder chain."
        );
        // Resolve the profile eagerly so reads between override_config and
        // load_config (e.g. conditional assembly) see the right value.
        self.shared.active_profile =
            resolve_profile(self.shared.forced_profile.as_deref(), &config);
        self.shared.preloaded_config = Some(config);
        self
    }

    /// Override a single config key on top of whatever
    /// [`load_config`](Self::load_config) loads — regardless of call order, and
    /// winning over [`override_config`](Self::override_config).
    ///
    /// If config is already loaded, the key is set immediately — in
    /// [`R2eConfig`](crate::config::R2eConfig) **and** in the
    /// [`LiveConfigRegistry`](crate::config::LiveConfigRegistry) slot, which is
    /// also pinned so a config provider's runtime watch cannot overwrite the
    /// override. Otherwise it is stashed and applied right after loading (the
    /// `@TestProfile` config-override equivalent), with the same pinning.
    ///
    /// **Typed config structs are not rebuilt by a late override.** The
    /// [`ConfigProperties`](crate::config::ConfigProperties) beans (and
    /// `#[config(section)]` sections) are constructed inside
    /// [`load_config`](Self::load_config) from the config as it stood then, so
    /// an `override_config_value` called *after* `load_config` is invisible to
    /// them — only the raw `R2eConfig` key, `#[config("key")]` injection, and
    /// the live registry see it. Override **before** `load_config` when a typed
    /// section must pick the value up.
    pub fn override_config_value(
        mut self,
        key: impl Into<String>,
        value: impl Into<crate::config::ConfigValue>,
    ) -> Self {
        let key = key.into();
        let value = value.into();
        if self.shared.pending_config.is_some() {
            // `load_config()` already built a Phase-1 preview; patch it so
            // `r2e_config()` / `config_flag()` reflect the override right away,
            // and stash it for Phase 2 so it pins both `R2eConfig`, typed
            // `ConfigProperties`, and `LiveConfigRegistry`.
            if let Some(config) = self.shared.config.as_mut() {
                config.set(&key, value.clone());
            }
            self.shared.config_overrides.push((key, value));
            return self;
        }
        match self.shared.config.as_mut() {
            Some(config) => {
                config.set(&key, value.clone());
                let patched = config.clone();
                self.shared.bean_registry.provide(patched);
                if let Some(live) = self.shared.live_config.as_ref() {
                    live.pin_set(key, value);
                }
            }
            None => {
                self.shared.config_overrides.push((key, value));
            }
        }
        self
    }

    /// Use a custom base config file instead of `application.yaml`.
    ///
    /// Applies to a later [`load_config`](Self::load_config). The profile
    /// overlay file is derived from the base name (`patina.yaml` + profile
    /// `test` → `patina-test.yaml`); secret resolution, the env overlay, and
    /// [`override_config_value`](Self::override_config_value) apply as usual.
    /// Combining this with [`override_config`](Self::override_config) (a
    /// pre-loaded config) is a panic — the file could not be honored.
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .with_config_file("patina.yaml")
    ///     .load_config::<RootConfig>()
    /// ```
    pub fn with_config_file(mut self, file: impl Into<std::path::PathBuf>) -> Self {
        self.shared.config_file = Some(file.into());
        self
    }

    /// Force the active profile, winning over `R2E_PROFILE` and `r2e.profile`.
    ///
    /// A later [`load_config`](Self::load_config) also overlays
    /// `application-{profile}.yaml`. Test harnesses use
    /// `with_profile("test")` instead of mutating the process environment
    /// (which would race with parallel tests).
    pub fn with_profile(mut self, profile: impl Into<String>) -> Self {
        let profile = profile.into();
        self.shared.active_profile = profile.clone();
        self.shared.forced_profile = Some(profile);
        self
    }

    /// Install a [`Plugin`](crate::Plugin) — the one and only plugin
    /// install site.
    ///
    /// Accepts any [`Plugin`](crate::Plugin) (the normal authoring surface) or
    /// [`PluginInstall`] (rare, full builder access). A `Plugin`'s
    /// [`build`](crate::Plugin::build) runs **inside** `build_state()` as a
    /// node of the bean graph: dependencies arrive constructed, config arrives
    /// loaded, and each element of its `Provided` tuple becomes an ordinary
    /// bean. Its effects apply in three stages (Graph → Routes → Finalize) and
    /// its `Controllers` are registered alongside feature-module controllers.
    ///
    /// **Call order does not matter**: `.plugin()` before or after
    /// `load_config()` / `.provide()` / `.register()` behaves identically —
    /// everything is resolved together at `build_state()`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use r2e_scheduler::Scheduler;
    /// use r2e_executor::Executor;
    ///
    /// AppBuilder::new()
    ///     .plugin(Scheduler)  // Deps = (PoolExecutor,) — built after Executor
    ///     .plugin(Executor)   // Scheduler runs ticks on the shared pool
    ///     .build_state()
    ///     .await
    /// ```
    pub fn plugin<Pl: PluginInstall>(self, plugin: Pl) -> WithPluginInstalled<Pl, P, R, Mods>
    where
        P: TAppend<Pl::Provisions>,
        // Nothing is checked at the call site: the plugin's `Deps` join `R` as
        // one group, verified against the final provision list at
        // `build_state()`, so a dependency may be provided or registered after
        // this call.
        Pl::Required: PushRequired<R>,
        Pl::Controllers: PushPluginCtrls<Pl, Mods>,
    {
        plugin.install(self)
    }

    /// Add a deferred action to be executed after state resolution.
    ///
    /// This is the low-level escape hatch. [`Plugin`](crate::Plugin) implementations
    /// usually reach for the effect sugar on
    /// [`PluginBuildContext`](crate::plugin::PluginBuildContext)
    /// (`ctx.add_layer(..)`, `ctx.on_shutdown(..)`, …) from inside `build`
    /// instead.
    ///
    /// # Example (sugar — preferred)
    ///
    /// ```ignore
    /// impl Plugin for MyPlugin {
    ///     type Provided = (MyToken,);
    ///     type Deps = ();
    ///     type Config = ();
    ///     type Controllers = ();
    ///
    ///     async fn build(
    ///         self,
    ///         _deps: (),
    ///         _config: Option<()>,
    ///         ctx: &mut PluginBuildContext,
    ///     ) -> Result<(MyToken,), PluginBuildError> {
    ///         let token = MyToken::new();
    ///         let handle = MyHandle::new(token.clone());
    ///
    ///         ctx.add_layer(move |router| router.layer(Extension(handle)));
    ///         ctx.on_shutdown(|| { /* cleanup */ });
    ///         Ok((token,))
    ///     }
    /// }
    /// ```
    pub fn add_deferred(mut self, action: DeferredAction) -> Self {
        self.shared.deferred_actions.push(action);
        self
    }

    /// Register a bean, async bean, or producer as an **override** of an
    /// existing registration of the same provided type — typically one added
    /// via [`with_default_bean`](Self::with_default_bean) /
    /// [`with_default_async_bean`](Self::with_default_async_bean) /
    /// [`with_default_producer`](Self::with_default_producer).
    ///
    /// Unlike [`register`](Self::register), this does **not** push the type
    /// onto the compile-time provision list `P` — the default registration
    /// already guarantees presence, and a duplicate slot would make
    /// `state.get::<T>()` ambiguous. The registry resolves the pair with
    /// last-wins semantics (the default is dropped).
    pub fn register_override<T: Registrable>(mut self) -> Self {
        T::register_into(&mut self.shared.bean_registry);
        self
    }

    /// Registration backend for feature modules, with all witnesses explicit:
    /// the public face is
    /// [`RegisterModule::register_module`](super::RegisterModule::register_module),
    /// which infers them.
    pub(crate) fn register_module_impl<M, DepIdx, ExpIdx, CtrlIdx, EndpIdx, PlugIdx>(
        mut self,
    ) -> ModuleRegistered<M, P, R, Mods>
    where
        M: FeatureModule,
        M::Plugins: ModulePlugins<P, R, Mods>,
        M::Providers: BeanList,
        <M::Providers as BeanList>::Provided: TAppend<ModulePluginProvisions<M>>,
        ModuleProvided<M>: TAppend<M::Imports>,
        M::Controllers: ControllerDepsList,
        // Encapsulation: provider deps, exports, and controller deps must
        // resolve inside the module scope (Provided ∪ brought-plugin beans ∪
        // Imports).
        <M::Providers as BeanList>::Deps: ModuleDepsSatisfied<ModuleScope<M>, DepIdx>,
        M::Exports: ExportsProvided<<M::Providers as BeanList>::Provided, ExpIdx>,
        <M::Controllers as ControllerDepsList>::Deps: ModuleDepsSatisfied<ModuleScope<M>, CtrlIdx>,
        // Non-HTTP endpoints (gRPC services) are checked exactly like
        // controllers: their aggregated `EndpointDeps::Deps` must resolve
        // inside the module scope, so they may inject private module beans.
        <M::Endpoints as ModuleEndpointSet>::Deps: ModuleDepsSatisfied<ModuleScope<M>, EndpIdx>,
        // Every required plugin must already be installed — in the *post-fold*
        // provision list, so a module may both bring and require a plugin.
        M::RequiredPlugins: RequiredPluginsInstalled<ModulePluginsP<M, P, R, Mods>, PlugIdx>,
        M::Exports: TAppend<ModulePluginsP<M, P, R, Mods>>,
    {
        // The plugins the module brings are installed FIRST, exactly as
        // `.plugin(..)` would install them (their provisions join the
        // app-global P, so the module's own providers can be scope-checked
        // against them), attributed to this module so a double install names
        // both owners.
        self.shared
            .bean_registry
            .set_plugin_owner(Some(crate::plugin::plugin_action_name::<M>()));
        let mut app = <M::Plugins as ModulePlugins<P, R, Mods>>::install_all(M::plugins(), self);
        app.bean_registry_mut().set_plugin_owner(None);

        // Providers are attributed to the module too: the graph is keyed by
        // type app-wide, so a private bean colliding with another module's, or
        // a failing constructor, is reported against the module that owns it.
        app.bean_registry_mut()
            .set_bean_owner(Some(crate::plugin::plugin_action_name::<M>()));
        <M::Providers as BeanList>::register_into(app.bean_registry_mut());
        app.bean_registry_mut().set_bean_owner(None);
        // Exports join P, imports join R, and M is queued on Mods. Provider
        // -internal deps are consumed by the module-local check above — they
        // must NOT join the global R (private providers are absent from P).
        app.with_updated_types_full()
    }

    /// Resolve the bean dependency graph and build the application state.
    ///
    /// Consumes the bean registry, topologically sorts all beans, constructs
    /// them in order (awaiting async beans/producers), then materializes the
    /// state: a type-level HList mirroring the provision list `P`, with one
    /// resolved bean instance per slot (see
    /// [`BuildHList`](crate::type_list::BuildHList)). The state type is fully
    /// inferred from the builder chain — there is no hand-written state struct.
    ///
    /// Beans are read out of the state by type via
    /// [`BeanAccess::get`](crate::type_list::BeanAccess::get)
    /// (`state.get::<T>()`), which monomorphizes to a fixed-offset field
    /// access.
    ///
    /// The `R` (requirements) list is checked against `P` (provisions) at
    /// compile time via the [`AllGroupsSatisfied`] bound: every bean dependency must
    /// be present in the provision list, or the compiler emits an error.
    ///
    /// Note: apps with more than ~127 registrations may need
    /// `#![recursion_limit = "512"]` at the crate root (the index-witness
    /// chains exceed rustc's default recursion limit).
    ///
    /// # Panics
    ///
    /// Panics if the bean graph has cycles, missing dependencies, or duplicate
    /// registrations. Use [`try_build_state`](Self::try_build_state) for a
    /// non-panicking alternative.
    pub async fn build_state<W, MW>(self) -> AppBuilder<BeanState<<P as BuildHList>::Output>>
    where
        P: BuildHList + ProvisionIndex,
        R: AllGroupsSatisfied<P::Index, W>,
        Mods: ModuleList<BeanState<<P as BuildHList>::Output>, MW>,
    {
        self.try_build_state::<W, MW>()
            .await
            .unwrap_or_else(|e| match e {
                // A configuration failure never reached the graph — do not
                // dress it up as a resolution failure.
                crate::beans::BeanError::ConfigLoad { .. }
                | crate::beans::BeanError::ControllerConfig { .. }
                | crate::beans::BeanError::EndpointConfig { .. }
                | crate::beans::BeanError::MissingTransportPlugin { .. }
                | crate::beans::BeanError::DuplicateEndpoint { .. } => panic!("{e}"),
                other => panic!("Failed to resolve bean dependency graph: {other}"),
            })
    }

    /// Resolve the bean dependency graph and build the HList application
    /// state, returning an error instead of panicking on resolution failure.
    ///
    /// See [`build_state`](Self::build_state).
    pub async fn try_build_state<W, MW>(
        mut self,
    ) -> Result<AppBuilder<BeanState<<P as BuildHList>::Output>>, crate::beans::BeanError>
    where
        P: BuildHList + ProvisionIndex,
        R: AllGroupsSatisfied<P::Index, W>,
        Mods: ModuleList<BeanState<<P as BuildHList>::Output>, MW>,
    {
        // Phase 2 of configuration loading runs first (async secret providers,
        // `ConfigProvider::load`, batch placeholder resolution, typed section
        // binding) so `tracing:` can come from the final resolved config and
        // any boot logs emitted by providers replay right after subscriber
        // installation.
        let config_outcome = self.finalize_config_async().await;

        // The subscriber first, before anything fallible: every later boot
        // error (including the asserts and a parked config failure below) is
        // logged through it, and the logs buffered since `capture_boot_logs()`
        // are replayed now.
        crate::runtime::tracing::install_tracing(
            self.shared.config.as_ref(),
            std::mem::take(&mut self.shared.tracing_layers),
            &std::mem::take(&mut self.shared.tracing_layer_sources),
        );

        assert!(
            self.shared.preloaded_config.is_none(),
            "override_config() was set but load_config() was never called — the \
             config would be silently ignored; add .load_config::<()>() (or a \
             typed variant) to the app assembly"
        );
        assert!(
            self.shared.config.is_some() || self.shared.config_overrides.is_empty(),
            "override_config_value() was set but load_config() was never called — \
             the override(s) would be silently ignored; add .load_config::<()>() \
             (or a typed variant) to the app assembly"
        );
        assert!(
            self.shared.config_file.is_none(),
            "with_config_file() was set but load_config() was never called — the \
             file would be silently ignored; add .load_config::<()>() (or a typed \
             variant) to the app assembly"
        );

        // A builder step that cannot return a `Result` (today: `load_config`,
        // a type-state transition mid-chain) parks its failure here. Surface it
        // before a single bean is constructed: nothing downstream can be
        // trusted once the configuration did not load.
        if let Some(err) = self.shared.deferred_boot_error.take() {
            return Err(err);
        }

        config_outcome?;

        let mut registry = std::mem::take(&mut self.shared.bean_registry);
        let scheduled_sources = registry.take_scheduled_sources();
        let event_subscribers = registry.take_event_subscribers();
        let service_sources = registry.take_service_sources();
        let on_start_hooks = registry.take_on_start_hooks();
        // Grab the deferred-fill graph handle before `resolve()` consumes the
        // registry; filled on every **successful** exit path below, right after
        // the resolved context lands in its final `Arc`. Plugin build factories
        // (and any bean holding a `GraphHandle`) then see the completed graph.
        // A failing path returns through `?` before its fill, so a handle held
        // by the caller of a failed boot stays empty. The handle takes a WEAK
        // reference: the graph is owned by the assembled app (see
        // `layers::graph_keep_alive`), never by the beans inside it.
        let graph_handle = registry.graph_handle();

        let finish = |shared: BuilderConfig,
                      state: BeanState<P::Output>,
                      ctx: Arc<crate::beans::BeanContext>| {
            Mods::register_controllers(
                AppBuilder::from_pre(shared, state, ctx)
                    .collect_service_sources(service_sources)
                    .collect_bean_scheduled_tasks(scheduled_sources)
                    .collect_bean_subscribers(event_subscribers)
                    .collect_bean_on_start(on_start_hooks),
            )
        };

        // Only inside the actual Subsecond hot-patch loop (`r2e::launch!`
        // marks it) do the process-global dev-reload caches engage. Merely
        // compiling with the feature — tests, examples' passthrough — keeps
        // every build cold, so unrelated builds in one process never serve
        // each other's cached graphs.
        #[cfg(feature = "dev-reload")]
        if crate::runtime::dev::hot_reload_loop_active() {
            type Cached<P> = (
                BeanState<<P as BuildHList>::Output>,
                Arc<crate::beans::BeanContext>,
                CancelToken,
            );

            // Phase 1: compute graph fingerprint (cheap — no bean construction)
            let (new_fp, per_bean_fps) = registry.compute_fingerprint()?;
            let cached_fp = crate::runtime::dev::get_cached_graph_fingerprint();
            let requires_resolution = registry.requires_resolution_on_cache_hit();

            if cached_fp == Some(new_fp)
                && !requires_resolution
                && let Some((cached_state, cached_ctx, root)) =
                    crate::runtime::dev::get_cached_state::<Cached<P>>()
                && !root.is_cancelled()
            {
                self.shared
                    .plugin_data
                    .insert(TypeId::of::<ShutdownRoot>(), Box::new(ShutdownRoot(root)));
                tracing::debug!("dev-reload: graph fingerprint unchanged, reusing cached state");
                graph_handle.fill(&cached_ctx);
                return finish(self.shared, cached_state, cached_ctx);
            }

            let reuse_plan = match (cached_fp, crate::runtime::dev::get_cached_ctx()) {
                (Some(old_fp), Some(old_ctx)) => {
                    let old_per_bean = crate::runtime::dev::get_cached_per_bean_fingerprints();
                    if old_fp != new_fp {
                        tracing::info!(
                            "dev-reload: graph fingerprint changed ({:#018x} → {:#018x}), rebuilding changed beans",
                            old_fp,
                            new_fp
                        );
                        for (type_id, name, bean_fp) in &per_bean_fps {
                            let changed = old_per_bean
                                .get(type_id)
                                .map(|&old| old != *bean_fp)
                                .unwrap_or(true);
                            if changed {
                                tracing::info!(
                                    bean = name,
                                    "dev-reload: bean changed — rebuilding"
                                );
                            }
                        }
                    }
                    let unchanged: std::collections::HashSet<std::any::TypeId> = per_bean_fps
                        .iter()
                        .filter(|(tid, _, fp)| old_per_bean.get(tid) == Some(fp))
                        .map(|(tid, _, _)| *tid)
                        .collect();
                    Some(crate::beans::ReusePlan { old_ctx, unchanged })
                }
                _ => None,
            };

            let mut ctx = registry.resolve_reusing(reuse_plan).await?;
            self.shared.bean_disposers = ctx.take_disposers();
            let state = <P as BuildHList>::build_bean_state(&ctx);
            let ctx = Arc::new(ctx);
            graph_handle.fill(&ctx);

            let root = shutdown_root(&mut self.shared.plugin_data);
            let builder = finish(self.shared, state.clone(), Arc::clone(&ctx))?;

            crate::runtime::dev::stage_cycle(
                &(state, Arc::clone(&ctx), root),
                &ctx,
                new_fp,
                per_bean_fps,
            );

            return Ok(builder);
        }

        // Cold path: prod, tests, and dev-reload builds outside the loop.
        let mut ctx = registry.resolve().await?;
        self.shared.bean_disposers = ctx.take_disposers();
        let state = <P as BuildHList>::build_bean_state(&ctx);
        let ctx = Arc::new(ctx);
        graph_handle.fill(&ctx);

        finish(self.shared, state, ctx)
    }
}

// `with_state` bypasses the bean graph entirely, so it cannot support pending
// feature modules (their controllers construct from the resolved context) —
// it is only available while `Mods = TNil`.
impl<P, R> AppBuilder<NoState, P, R, TNil> {
    /// Provide a pre-built state directly (backward-compatible path).
    ///
    /// This skips the bean graph entirely. The bean registry is discarded and
    /// the retained bean context is empty. No compile-time provision checking
    /// is performed.
    ///
    /// **Controllers are not supported on this path**: controller cores are
    /// constructed from the bean context, which is empty here — registering a
    /// controller with `#[inject]` fields panics at startup.
    /// **Pre-state plugins don't run either**: their `build` executes as a
    /// bean-graph node inside `build_state()`, so on this path everything
    /// `build` would have produced — beans, layers, routes, serve hooks, data
    /// stored from the *build* context — never materializes, cleanup hooks
    /// included (nothing was built to clean up). What *does* still run is
    /// whatever `setup` deposited (`store_data`, `add_deferred`): those are
    /// plain deferred actions, and this path executes deferred actions against
    /// the empty graph, so setup-stored data IS present. A plugin's effect
    /// action finds its slot empty and logs a `debug!` no-op. Use it only for raw-router apps
    /// (`register_routes`, `merge_router`); an app with no beans that needs
    /// plugins should call `.build_state().await` (state = empty HList).
    ///
    /// The `tracing` subscriber is installed here exactly as `build_state()`
    /// does (the `tracing:` section plus the contributed layers).
    pub fn with_state<S: Clone + Send + Sync + 'static>(mut self, state: S) -> AppBuilder<S> {
        assert!(
            self.shared.secret_providers.is_empty() && self.shared.config_providers.is_empty(),
            "with_secret_provider() / with_config_provider() requires build_state().await — \
             with_state() is synchronous and skips async config/secret provider resolution"
        );
        crate::runtime::tracing::install_tracing(
            self.shared.config.as_ref(),
            std::mem::take(&mut self.shared.tracing_layers),
            &std::mem::take(&mut self.shared.tracing_layer_sources),
        );
        AppBuilder::<S>::from_pre(
            self.shared,
            state,
            Arc::new(crate::beans::BeanContext::empty()),
        )
    }
}
