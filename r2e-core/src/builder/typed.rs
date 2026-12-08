//! Typed phase of [`AppBuilder`]: controllers, plugins, layers, lifecycle
//! hooks, and assembly (`build()` / `prepare()` / `serve()`).

use super::*;

// ── Typed phase (state resolved) ────────────────────────────────────────────

impl<T: Clone + Send + Sync + 'static> AppBuilder<T> {
    pub(crate) fn collect_service_sources(
        mut self,
        service_sources: Vec<(
            &'static str,
            crate::runtime::service::StopSpec,
            crate::beans::ServiceSourceHook,
        )>,
    ) -> Self {
        for (name, stop, hook) in service_sources {
            let ctx = Arc::clone(&self.bean_context);
            self = self.register_service(name, stop, move |token| {
                tracing::debug!(service = name, "started bean service");
                hook(&ctx, token)
            });
        }
        self
    }

    /// Spawn a background task on the lane its [`StopPhase`] selects, and
    /// register whatever stops it. Shared by
    /// [`spawn_service`](Self::spawn_service) and
    /// [`collect_service_sources`](Self::collect_service_sources); `run`
    /// receives the [`CancelToken`] and returns the service future.
    ///
    /// `name` labels the handle: it is what the `shutdown_grace_period`
    /// warning names when this service is the one that did not stop in time.
    ///
    /// - [`StopPhase::Early`]: a child of the app shutdown root on the tracked
    ///   lane, cancelled by a plugin sync hook at step 2 and joined with every
    ///   other tracked handle after the HTTP drain;
    /// - [`StopPhase::AfterDrain`]: a child of the **post-drain** root on its
    ///   own lane, untouched until the drain and the tracked-handle join are
    ///   over, then cancelled and joined on its own, in `order`.
    fn register_service<F, Fut>(
        mut self,
        name: &'static str,
        stop: crate::runtime::service::StopSpec,
        run: F,
    ) -> Self
    where
        F: FnOnce(CancelToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        // The service task owns the graph while it runs: `spawn_service` tasks
        // are only *best-effort* awaited (an elapsed `shutdown_grace_period`,
        // or a dropped `run()` future under `r2e dev`, leaves them detached and
        // running), and a `BackgroundService` resolving through a `GraphHandle`
        // must not see a dead graph on those paths.
        let graph = Arc::clone(&self.bean_context);

        if stop.phase == StopPhase::AfterDrain {
            // A CHILD of the post-drain root — NOT of the app shutdown root,
            // which step 3 cancels: this service must outlive that. The root's
            // drop guard (armed in `start_lifecycle`) is what still reaches it
            // on the uncontrolled exits (a panic, a dropped `run()` future).
            let token = post_drain_root(&mut self.shared.plugin_data).child_token();
            let lane = self
                .shared
                .plugin_data
                .entry(TypeId::of::<PostDrainServices>())
                .or_insert_with(|| Box::new(PostDrainServices::default()))
                .downcast_ref::<PostDrainServices>()
                .expect("PostDrainServices type mismatch in plugin_data")
                .clone();
            let order = stop.order;
            return self.on_start(move |_state| async move {
                let fut = run(token.clone());
                lane.spawn_owning(name, order, graph, token, fut);
                Ok(())
            });
        }

        // A CHILD of the app shutdown root, not a fresh token. The sync
        // shutdown hook below cancels it early in the normal shutdown sequence
        // (before the HTTP drain, as documented), and cancelling the root
        // reaches it too — which is what covers the paths where no hook runs at
        // all: a panic unwinding out of `run_inner`, or the `run()` future
        // being dropped under an `r2e dev` hot patch. Liveness must not depend
        // on a hook firing.
        let token = shutdown_root(&mut self.shared.plugin_data).child_token();
        let shutdown_token = token.clone();

        // Get-or-insert the shared ServiceHandles collector in plugin_data so
        // `run_with_listener` can await all service tasks on shutdown.
        let handles = self
            .shared
            .plugin_data
            .entry(TypeId::of::<ServiceHandles>())
            .or_insert_with(|| Box::new(ServiceHandles::default()))
            .downcast_ref::<ServiceHandles>()
            .expect("ServiceHandles type mismatch in plugin_data")
            .clone();

        self = self.on_start(move |_state| async move {
            handles.spawn_owning(name, graph, run(token));
            Ok(())
        });
        self.plugin_shutdown_hooks.push(Box::new(move || {
            shutdown_token.cancel();
        }));
        self
    }

    /// Internal: construct a typed builder from the pre-state shared config.
    ///
    /// `bean_context` is the resolved bean graph (retained so controllers and
    /// background services can be constructed by type); the `with_state` path
    /// passes an empty context.
    pub(super) fn from_pre(
        mut shared: BuilderConfig,
        state: T,
        bean_context: Arc<crate::beans::BeanContext>,
    ) -> Self {
        // Take the deferred actions before creating the builder. The loaded
        // config is moved out too, so it can be lent to every `DeferredContext`
        // (plugins load their typed `Config` from it in `configure`).
        let deferred_actions = std::mem::take(&mut shared.deferred_actions);
        let deferred_config = shared.config.clone();
        // Pre-destroy disposers drained from the resolved graph at build_state().
        let bean_disposers = std::mem::take(&mut shared.bean_disposers);

        // Drop the bean registry since it's been consumed.
        shared.bean_registry = BeanRegistry::new();
        // Pre-state controller registrations (routes, lifecycle queues and
        // cores alike) do not survive this transition: the typed builder
        // starts with empty route/hook queues below, so the per-type core
        // store must start empty with them. Keeping it would make a type
        // registered again here look already wired and skip its lifecycle.
        // Both `build_state()` and `with_state()` come through here.
        shared.endpoint_cores = Default::default();

        let mut builder = Self {
            shared,
            state,
            bean_context,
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
            bean_disposers: Vec::new(),
            _provided: PhantomData,
            _required: PhantomData,
            _modules: PhantomData,
        };

        // Execute deferred actions (new API). They run here — after the bean
        // graph is resolved — so `ctx.bean_context()` exposes the fully
        // materialized graph (this is what backs plugin `configure`/`Deps`).
        for action in deferred_actions {
            let mut ctx = DeferredContext {
                layers: &mut builder.shared.custom_layers,
                router_wraps: &mut builder.shared.router_wraps,
                plugin_data: &mut builder.shared.plugin_data,
                serve_hooks: &mut builder.serve_hooks,
                shutdown_hooks: &mut builder.plugin_shutdown_hooks,
                async_shutdown_hooks: &mut builder.plugin_async_shutdown_hooks,
                post_drain_async_hooks: &mut builder.plugin_post_drain_async_hooks,
                bean_context: &builder.bean_context,
                config: deferred_config.as_ref(),
                routes_effects: &mut builder.shared.routes_effects,
                normalize_path: &mut builder.shared.normalize_path,
                dev_reload_applied: &mut builder.shared.dev_reload_applied,
            };
            (action.action)(&mut ctx);
        }

        // Bean pre-destroy disposers run within the async shutdown phase, at the
        // very end (after plugin async-shutdown hooks and controller disposers).
        // Reverse registration order among themselves was applied during
        // resolution. Held separately (not merged into the plugin hooks) so
        // controller `#[pre_destroy]` hooks can run *before* them.
        builder.bean_disposers = bean_disposers;

        builder
    }
}

impl<T: Clone + Send + Sync + 'static> AppBuilder<T> {
    /// The application state.
    ///
    /// After [`build_state`](AppBuilder::build_state) this is the HList of
    /// resolved beans; read individual beans with `state().get::<T>()`
    /// (see [`BeanAccess`](crate::type_list::BeanAccess)).
    pub fn state(&self) -> &T {
        &self.state
    }

    /// The resolved bean graph, retained through the typed phase.
    ///
    /// Controller cores and background services are constructed from this
    /// context by type. Empty on the [`with_state`](AppBuilder::with_state)
    /// path.
    pub fn bean_context(&self) -> &Arc<crate::beans::BeanContext> {
        &self.bean_context
    }

    /// Install the dev-reload endpoints and the `Cache-Control: no-store`
    /// layer, once. Used by `prepare()`'s automatic install; the
    /// [`DevReload`](crate::builtins::DevReload) plugin claims the same
    /// one-shot slot through
    /// [`DeferredContext::mark_dev_reload_applied`](crate::plugin::DeferredContext::mark_dev_reload_applied).
    #[cfg(feature = "dev-reload")]
    pub(crate) fn apply_dev_reload(mut self) -> Self {
        if self.shared.dev_reload_applied {
            return self;
        }
        self.shared.dev_reload_applied = true;
        self.register_routes(crate::runtime::dev::dev_routes())
            .with_layer_fn(|routes| routes.middleware_fn(crate::runtime::dev::dev_headers_middleware))
    }

    // ── Layer primitives ────────────────────────────────────────────────

    /// Apply a Tower layer to the entire application.
    ///
    /// The layer is applied during `build()`. Multiple calls are applied in
    /// order. The layer must satisfy the same bounds as
    /// [`Routes::layer`](crate::http::Routes::layer) — see
    /// [`RouteLayer`](crate::http::routing::RouteLayer).
    ///
    /// # Example
    ///
    /// ```ignore
    /// use r2e::http::layers::timeout::TimeoutLayer;
    /// use std::time::Duration;
    ///
    /// AppBuilder::new()
    ///     .with_layer(TimeoutLayer::new(Duration::from_secs(30)))
    /// ```
    ///
    /// The layer lands in the default [`LayerSlot::App`](crate::plugin::LayerSlot)
    /// band: inside every plugin layer of the `Trace`, `Metrics`, `Cors` and
    /// `Auth` bands, whatever the call order. Use
    /// [`with_layer_in`](Self::with_layer_in) to pick another band.
    pub fn with_layer<L>(self, layer: L) -> Self
    where
        L: crate::http::routing::RouteLayer,
    {
        self.with_layer_in(crate::plugin::LayerSlot::App, layer)
    }

    /// [`with_layer`](Self::with_layer) in a given band — see
    /// [`LayerSlot`](crate::plugin::LayerSlot). Use it for an app-level layer
    /// whose position matters: a hand-built CORS layer goes in
    /// `LayerSlot::Cors` so it stays outside any auth gate.
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .with_layer_in(LayerSlot::Cors, my_cors_layer)
    /// ```
    pub fn with_layer_in<L>(mut self, slot: crate::plugin::LayerSlot, layer: L) -> Self
    where
        L: crate::http::routing::RouteLayer,
    {
        self.shared
            .custom_layers
            .push((slot, Box::new(move |routes| routes.layer(layer))));
        self
    }

    /// Apply a custom transformation to the assembled routes.
    ///
    /// This is an escape hatch for cases where `with_layer` is too
    /// restrictive. The closure receives the `r2e::http::Routes` and must
    /// return a new one.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .with_layer_fn(|routes| {
    ///         routes.layer(some_complex_layer)
    ///     })
    /// ```
    ///
    /// Runs in the default [`LayerSlot::App`](crate::plugin::LayerSlot) band:
    /// routes the closure adds (`routes.nest(..)`, `routes.merge(..)`) are
    /// wrapped by the layers of the outer bands (trace, metrics, CORS, auth
    /// gates), not by the `App` layers registered before it.
    pub fn with_layer_fn<F>(self, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.with_layer_fn_in(crate::plugin::LayerSlot::App, f)
    }

    /// [`with_layer_fn`](Self::with_layer_fn) in a given band — see
    /// [`LayerSlot`](crate::plugin::LayerSlot).
    pub fn with_layer_fn_in<F>(mut self, slot: crate::plugin::LayerSlot, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.shared.custom_layers.push((slot, Box::new(f)));
        self
    }

    /// Semantic alias for [`with_layer_fn`](Self::with_layer_fn) when using
    /// `tower::ServiceBuilder`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use tower::ServiceBuilder;
    /// use r2e::http::layers::timeout::TimeoutLayer;
    ///
    /// AppBuilder::new()
    ///     .with_service_builder(|routes| {
    ///         routes.layer(
    ///             ServiceBuilder::new()
    ///                 .layer(TimeoutLayer::new(Duration::from_secs(30)))
    ///         )
    ///     })
    /// ```
    pub fn with_service_builder<F>(self, f: F) -> Self
    where
        F: FnOnce(crate::http::Routes) -> crate::http::Routes + Send + 'static,
    {
        self.with_layer_fn(f)
    }

    // ── State-dependent methods ─────────────────────────────────────────

    /// Register a startup hook that runs before the server starts listening.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .on_start(|state| Box::pin(async move {
    ///         sqlx::query("SELECT 1").execute(&state.pool).await?;
    ///         Ok(())
    ///     }))
    /// ```
    pub fn on_start<F, Fut>(mut self, hook: F) -> Self
    where
        F: FnOnce(T) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
            + Send
            + 'static,
    {
        self.startup_hooks
            .push(Box::new(move |state| Box::pin(hook(state))));
        self
    }

    /// Like [`on_start`](Self::on_start), but runs **once per process**.
    ///
    /// Under `r2e dev` the binary is hot-patched in place: the app is
    /// re-assembled on every patch, in the same process, with the same PID and
    /// the same OS resources. Work that is idempotent-by-boot in production —
    /// crash recovery, claiming a lock, a one-off backfill, priming an
    /// external system — is *not* idempotent under that loop. This is the
    /// declarative form of the `static BOOTED: AtomicBool` guard apps hand-roll
    /// around such work.
    ///
    /// Semantics:
    ///
    /// - **Production**: identical to `on_start` — there is exactly one cycle,
    ///   so the hook runs exactly once, at that boot.
    /// - **Under `r2e dev`**: runs on the first cycle only. Later hot patches
    ///   skip it, *including* a patch that changed the closure itself — the
    ///   guard is a process-global flag, not a fingerprint of the code. If you
    ///   are iterating on the body of a once-hook, restart the process (a cold
    ///   change to `Cargo.toml`/`build.rs`/`env.rs` restarts it for you).
    /// - The hook still runs in the same lifecycle slot as `on_start` (after
    ///   the serve hooks), and an `Err` still aborts boot.
    ///
    /// Note that a first cycle whose startup *failed* consumed nothing: the
    /// flag is set only after the whole `on_start` phase succeeded.
    pub fn on_start_once<F, Fut>(mut self, hook: F) -> Self
    where
        F: FnOnce(T) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Box<dyn std::error::Error + Send + Sync>>>
            + Send
            + 'static,
    {
        self.startup_hooks.push(Box::new(move |state| {
            Box::pin(async move {
                if crate::runtime::dev::once_start_consumed() {
                    tracing::debug!(
                        "dev-reload: skipping an `on_start_once` hook (already run this process)"
                    );
                    return Ok(());
                }
                hook(state).await
            })
        }));
        self
    }

    /// Register a shutdown hook that runs after the server stops.
    ///
    /// The hook receives the application state, mirroring [`on_start`](Self::on_start).
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .on_stop(|_state| async { tracing::info!("Bye"); })
    /// ```
    pub fn on_stop<F, Fut>(mut self, hook: F) -> Self
    where
        F: FnOnce(T) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.shutdown_hooks
            .push(Box::new(move |state| Box::pin(hook(state))));
        self
    }

    /// Register a drain hook, awaited when shutdown is triggered — **before**
    /// the server stops accepting connections.
    ///
    /// This is the place for "prepare the outside world for our departure"
    /// work: flip a readiness endpoint to unready, wait for the load balancer
    /// to deregister, broadcast a drain notice. The server keeps serving
    /// normally while drain hooks run; once all of them (and plugin shutdown
    /// hooks) complete, the listener stops accepting and in-flight requests
    /// finish. Compare [`on_stop`](Self::on_stop), which runs *after* the
    /// drain completes.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .on_drain(|state| async move {
    ///         state.get::<Readiness>().set_draining();
    ///         r2e::rt::sleep(Duration::from_secs(5)).await; // LB deregistration
    ///     })
    /// ```
    pub fn on_drain<F, Fut>(mut self, hook: F) -> Self
    where
        F: FnOnce(T) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.drain_hooks
            .push(Box::new(move |state| Box::pin(hook(state))));
        self
    }

    /// Bound the **tracked-handle join** phase of shutdown, per handle.
    ///
    /// After the HTTP drain, tracked background tasks (`spawn_service`,
    /// gRPC/QUIC drains, [`ServeContext::track`](crate::builder::ServeContext::track))
    /// are joined. `duration` is the budget of **each handle separately**, and
    /// the handles are joined concurrently — one service ignoring its
    /// `CancelToken` is abandoned after `duration` with a warning naming it,
    /// and does not eat the budget of the others. The whole phase therefore
    /// takes at most `duration`, not `duration × services`.
    ///
    /// What it does **not** cover:
    ///
    /// | Phase | Bound by |
    /// |---|---|
    /// | [`on_drain`](Self::on_drain) hooks | nothing (they run before the drain) |
    /// | HTTP drain (in-flight requests) | [`drain_timeout`](Self::drain_timeout) |
    /// | tracked-handle join | **this**, per handle |
    /// | [`on_stop`](Self::on_stop) hooks | nothing — they **always** run |
    ///
    /// `on_stop` hooks used to share this budget and could be skipped entirely
    /// when a stuck service exhausted it. They no longer are: they carry
    /// application-state reconciliation (marking interrupted runs cancelled,
    /// releasing an advisory lock) and are treated as must-run.
    ///
    /// By default there is **no** grace period — shutdown waits indefinitely
    /// for tracked tasks.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .shutdown_grace_period(Duration::from_secs(5))
    ///     .serve("0.0.0.0:3000").await
    /// ```
    pub fn shutdown_grace_period(mut self, duration: Duration) -> Self {
        self.shared.shutdown_grace_period = Some(duration);
        self
    }

    /// Bound the **HTTP drain**: how long in-flight requests may keep running
    /// after the listener has stopped accepting.
    ///
    /// The drain is bounded **by default** —
    /// [`DEFAULT_DRAIN_TIMEOUT`](crate::runtime::drain::DEFAULT_DRAIN_TIMEOUT)
    /// (30s, Spring's `timeout-per-shutdown-phase`). This method overrides that
    /// default, and wins over the `server.drain-timeout` config key.
    ///
    /// Unbounded is the plain-axum behavior and is reachable only on purpose,
    /// through [`drain_timeout_unbounded`](Self::drain_timeout_unbounded):
    /// with no bound, a single client holding a request — or an open SSE /
    /// streaming response — keeps the process alive forever, and
    /// `shutdown_grace_period` cannot help because it only starts once the
    /// drain is over.
    ///
    /// When the timeout elapses, a `warn!` names it and the remaining
    /// connections are abandoned (the serve future is dropped, closing them).
    /// Shutdown then continues normally: the tracked-handle join and the
    /// `on_stop` hooks still run.
    ///
    /// Applies identically to both serving strategies — under sharded serving
    /// (`server.workers`) each worker bounds its own drain, so the whole set
    /// still finishes within `duration` of the shutdown signal.
    ///
    /// # Example
    ///
    /// ```ignore
    /// AppBuilder::new()
    ///     .drain_timeout(Duration::from_secs(10))       // in-flight requests
    ///     .shutdown_grace_period(Duration::from_secs(5)) // background services
    ///     .serve("0.0.0.0:3000").await
    /// ```
    pub fn drain_timeout(mut self, duration: Duration) -> Self {
        self.shared.drain_timeout = Some(Some(duration));
        self
    }

    /// Opt out of the HTTP-drain bound entirely: wait for every in-flight
    /// request, however long it takes (the plain-axum behavior).
    ///
    /// This is the explicit escape hatch from the 30s default
    /// ([`DEFAULT_DRAIN_TIMEOUT`](crate::runtime::drain::DEFAULT_DRAIN_TIMEOUT)),
    /// for apps whose in-flight work must never be abandoned. It wins over the
    /// `server.drain-timeout` config key, and there is no config value that
    /// means "unbounded" — dropping the bound is a code decision.
    ///
    /// Be aware of what it costs: one client holding a request or a long-lived
    /// SSE/streaming response open keeps the process alive indefinitely, and
    /// no other shutdown budget can rescue it.
    pub fn drain_timeout_unbounded(mut self) -> Self {
        self.shared.drain_timeout = Some(None);
        self
    }

    /// Register a hand-written [`Routes`](crate::http::Routes) fragment to be
    /// merged into the application.
    ///
    /// # The fragment's fallback is the application's
    ///
    /// Routes are merged, not mounted: a `.fallback(..)` on the fragment
    /// answers **every** unmatched request of the application, not only those
    /// near the fragment's own paths. It replaces the framework 404, so those
    /// responses leave the application's error envelope
    /// (`error_projection::<E>()`) — a warning is logged at boot when both are
    /// present. To keep a fallback local to a prefix, nest the fragment first:
    /// `register_routes(Routes::new().nest("/legacy", legacy))`.
    ///
    /// # Panics
    ///
    /// When the fragment carries a fallback and one is already registered
    /// (another fragment, or a controller `#[fallback]`): an application has a
    /// single fallback. The message names both registrations.
    #[track_caller]
    pub fn register_routes(mut self, routes: crate::http::Routes<T>) -> Self {
        let at = std::panic::Location::caller();
        self.shared
            .claim_fallback(&routes, || super::FallbackOrigin::raw_router(at));
        self.routes.push(routes);
        self
    }

    /// Escape hatch: merge hand-written routes alongside controllers.
    ///
    /// Raw routes benefit from global plugins (HttpTrace, CORS) and panic capture,
    /// but do NOT get controller-level DI, interceptors, or guards. To mount a
    /// pre-existing backend router, bridge it first with
    /// `r2e::http::axum_compat::from_router`.
    ///
    /// They are also absent from the route metadata: a
    /// [`with_meta_consumer::<RouteInfo, _>`](Self::with_meta_consumer) (and so
    /// the OpenAPI document) only sees the routes `#[routes]` generated. The
    /// fragment is an opaque router whose route table the backend does not
    /// expose, so nothing lists the routes of the final router.
    ///
    /// This is a convenience alias for [`register_routes`](Self::register_routes),
    /// with the same fallback rule: the router's `.fallback(..)` becomes the
    /// application's, and a second one is a boot panic.
    #[track_caller]
    pub fn merge_router(self, routes: crate::http::Routes<T>) -> Self {
        self.register_routes(routes)
    }

    /// Backend of the spawn path, without the dependency witness. The public
    /// face is [`SpawnService::spawn_service`](super::SpawnService::spawn_service),
    /// an extension trait so that `DepIdx` — the indices proving the service's
    /// `Deps` are all in the state — is inferred rather than turbofished
    /// (Rust forbids partial turbofish).
    ///
    /// # Panics
    ///
    /// Panics if config keys declared by the service are missing.
    pub(crate) fn spawn_service_impl<C: ServiceComponent>(self) -> Self {
        self.try_spawn_service_impl::<C>().unwrap_or_else(|err| {
            panic!(
                "{}",
                crate::config::ConfigErrorReport::scoped(
                    "service",
                    &std::any::type_name::<C>(),
                    &err
                )
            )
        })
    }

    /// Non-panicking spawn backend; see
    /// [`spawn_service_impl`](Self::spawn_service_impl).
    ///
    /// The service's declared [`config_keys`](ServiceComponent::config_keys)
    /// and [`config_sections`](ServiceComponent::config_sections) are validated
    /// **before** `from_context` runs, so a missing `#[config]` key — or a
    /// missing/ill-typed key inside a `#[config_section]` — is an aggregated
    /// report naming every problem instead of a fail-late panic inside
    /// `R2eConfig::get` / `ConfigProperties::from_config`.
    pub(crate) fn try_spawn_service_impl<C: ServiceComponent>(
        self,
    ) -> Result<Self, crate::config::ConfigValidationError> {
        if let Some(config) = &self.shared.config {
            let mut errors = crate::config::validate_declared_keys(
                std::any::type_name::<C>(),
                &C::config_keys(),
                config,
            );
            errors.extend(crate::config::validate_declared_sections(
                &C::config_sections(),
                config,
            ));
            if !errors.is_empty() {
                return Err(crate::config::ConfigValidationError { errors });
            }
        }
        let service = C::from_context(&self.bean_context);
        let name = std::any::type_name::<C>();
        let gate = C::enabled_gate();
        // The global `services.enabled` switch, captured from the same config
        // the service was validated against.
        let globally_enabled =
            crate::runtime::service::services_enabled(self.shared.config.as_ref());
        let stop = crate::runtime::service::StopSpec::of::<C>();
        Ok(self.register_service(name, stop, move |token| async move {
            // Both gates are read at spawn time, on the constructed instance:
            // everything above (registration, `from_context`, config
            // validation) has already happened unconditionally, exactly as it
            // does for an enabled service.
            if !globally_enabled {
                crate::runtime::service::log_services_globally_disabled();
                return;
            }
            if !service.enabled() {
                crate::runtime::service::log_service_disabled(name, gate);
                return;
            }
            service.start(token).await;
        }))
    }

    /// Get plugin data by type.
    ///
    /// Returns a reference to plugin data previously stored via
    /// [`DeferredContext::store_data`].
    pub fn get_plugin_data<D: Any + Send + Sync + 'static>(&self) -> Option<&D> {
        self.shared
            .plugin_data
            .get(&TypeId::of::<D>())
            .and_then(|boxed| boxed.downcast_ref::<D>())
    }

    /// The builder's one runtime core for endpoint type `C`, constructing it
    /// with `make` on first use (#1215).
    ///
    /// Every transport registration of a type goes through this store —
    /// `register_controller` and `register_mcp_service` today — so a type
    /// registered several times (a controller mounted by two prefixed
    /// modules) has exactly one core: the first registration constructs it,
    /// the others share the `Arc`. Per builder, not per process (dev-reload
    /// rebuilds the builder each cycle).
    #[doc(hidden)]
    pub fn endpoint_core_or_insert<C>(
        &mut self,
        make: impl FnOnce(&T, &crate::beans::BeanContext) -> C,
    ) -> Arc<C>
    where
        C: Send + Sync + 'static,
    {
        let id = TypeId::of::<C>();
        if let Some(core) = self.shared.endpoint_cores.cores.get(&id) {
            return Arc::clone(core)
                .downcast::<C>()
                .unwrap_or_else(|_| unreachable!("endpoint core store is keyed by TypeId"));
        }
        let core = Arc::new(make(&self.state, &self.bean_context));
        self.shared
            .endpoint_cores
            .cores
            .insert(id, Arc::clone(&core) as Arc<dyn Any + Send + Sync>);
        core
    }

    /// Registration backend with all witnesses explicit: the public face is
    /// [`RegisterController::register_controller`](super::RegisterController::register_controller),
    /// which infers `W` (extraction markers) and `DepIdx` (dependency indices).
    ///
    /// # Panics
    ///
    /// Panics if config keys or sections declared on the controller fail
    /// validation.
    pub(crate) fn register_controller_impl<C, W, DepIdx>(self) -> Self
    where
        C: Controller<T, W>,
        C::Deps: crate::type_list::AllSatisfied<T, DepIdx>,
    {
        self.register_controller_unchecked_impl::<C, W>()
    }

    /// Non-panicking registration backend; see
    /// [`register_controller_impl`](Self::register_controller_impl).
    pub(crate) fn try_register_controller_impl<C, W, DepIdx>(
        self,
    ) -> Result<Self, crate::config::ConfigValidationError>
    where
        C: Controller<T, W>,
        C::Deps: crate::type_list::AllSatisfied<T, DepIdx>,
    {
        self.try_register_controller_unchecked_impl::<C, W>()
    }

    /// Registration backend **without** the global dependency check.
    ///
    /// Used by the feature-module fold
    /// ([`ModuleList`](crate::di::module::ModuleList)): module controllers are
    /// dependency-checked module-locally at `register_module` (their deps may
    /// include private module beans, absent from the state); their cores
    /// construct from the retained bean context, where those beans exist.
    /// Everything else must go through the checked variants above.
    ///
    /// # Panics
    ///
    /// Panics if config keys or sections declared on the controller fail
    /// validation.
    pub(crate) fn register_controller_unchecked_impl<C, W>(self) -> Self
    where
        C: Controller<T, W>,
    {
        self.try_register_controller_unchecked_impl::<C, W>()
            .unwrap_or_else(|err| {
                panic!(
                    "{}",
                    crate::config::ConfigErrorReport::scoped(
                        "controller",
                        &std::any::type_name::<C>(),
                        &err
                    )
                )
            })
    }

    /// Non-panicking variant of
    /// [`register_controller_unchecked_impl`](Self::register_controller_unchecked_impl).
    pub(crate) fn try_register_controller_unchecked_impl<C, W>(
        self,
    ) -> Result<Self, crate::config::ConfigValidationError>
    where
        C: Controller<T, W>,
    {
        self.try_register_controller_unchecked_at::<C, W>(None)
    }

    /// Unchecked registration at an HTTP mount point.
    ///
    /// `prefix` is a feature module's
    /// [`PATH_PREFIX`](crate::di::module::FeatureModule::PATH_PREFIX): the
    /// controller's router is nested under it and the `RouteInfo` this
    /// registration collected is rewritten to the mounted path, so OpenAPI and
    /// every other metadata consumer see what is actually served. `None` mounts
    /// at the app root (the historical behavior).
    pub(crate) fn try_register_controller_unchecked_at<C, W>(
        mut self,
        prefix: Option<&'static str>,
    ) -> Result<Self, crate::config::ConfigValidationError>
    where
        C: Controller<T, W>,
    {
        let meta_before = self
            .meta_registry
            .get_or_empty::<crate::di::meta::RouteInfo>()
            .len();
        C::register_meta(&mut self.meta_registry);
        if let Some(prefix) = prefix
            && let Some(routes) = self
                .meta_registry
                .get_mut::<crate::di::meta::RouteInfo>()
                .filter(|r| r.len() > meta_before)
            {
                for info in &mut routes[meta_before..] {
                    info.path = crate::di::module::join_path_prefix(prefix, &info.path);
                }
            }

        // Auto-validate config keys and sections declared on this controller
        if let Some(config) = &self.shared.config {
            let errors = C::validate_config(config);
            if !errors.is_empty() {
                return Err(crate::config::ConfigValidationError { errors });
            }
        }

        // Construct and bind app-scoped controllers only after config
        // validation, so configuration errors retain their aggregated report.
        // State-generic controllers construct from the retained bean context
        // (by type); named-state controllers read the typed state.
        //
        // The core comes from the builder's per-type store. One type = one
        // core per builder, so its lifecycle is wired exactly once — by the
        // FIRST controller registration of the type. A type mounted
        // several times (two prefixed modules) gets its routes on every
        // mount, but one `fill_decos`, one `#[post_construct]`/`#[on_start]`/
        // `#[pre_destroy]` run, one set of scheduled tasks and consumers.
        let first = self
            .shared
            .endpoint_cores
            .controllers
            .insert(TypeId::of::<C>());
        let core = self.endpoint_core_or_insert::<C>(C::construct);
        let state = &self.state;

        // Fill the core's decorator slot from the resolved graph — once, right
        // after construct, before scheduled tasks are built and before any
        // consumer or direct call can fire. No-op for controllers without
        // intercepted `#[scheduled]`/`#[consumer]` methods.
        if first {
            C::fill_decos(&core, &self.bean_context);
        }

        let routes = C::routes(state, Arc::clone(&core), &self.bean_context);
        let routes = match prefix {
            Some(prefix) => crate::http::Routes::new().nest(prefix, routes),
            None => routes,
        };
        self.shared.claim_fallback(&routes, || {
            super::FallbackOrigin::controller(std::any::type_name::<C>())
        });
        self.routes.push(routes);

        if first {
            self.wire_controller_lifecycle::<C, W>(core);
        }

        Ok(self)
    }

    /// Queue the lifecycle and background members of a controller core:
    /// `#[post_construct]`, `#[on_start]`, scheduled tasks, `#[pre_destroy]`
    /// and consumers. Called once per type per builder, by its first
    /// controller registration.
    fn wire_controller_lifecycle<C, W>(&mut self, core: Arc<C>)
    where
        C: Controller<T, W>,
    {
        // Queue this core's `#[post_construct]` hooks — awaited at startup
        // before consumer registrations (no-op future for controllers without
        // `#[post_construct]`).
        self.post_construct_registrations
            .push(C::post_construct(Arc::clone(&core)));

        // Queue this core's `#[on_start]` hooks — merged with the bean hooks
        // into one order-sorted list and awaited at server startup, after the
        // consumer registrations and before the builder's `on_start` closures.
        // The default `Controller::on_start` returns an empty vec, so this is
        // free for controllers without the attribute.
        self.on_start_hooks.extend(C::on_start(Arc::clone(&core)));

        // Collect scheduled tasks (type-erased) and add to the task registry if present.
        // Tasks capture the state, so we need to pass it here.
        {
            let boxed_tasks =
                C::scheduled_tasks_boxed(&self.state, Arc::clone(&core), &self.bean_context);
            if !boxed_tasks.is_empty() {
                if let Some(registry) = self.get_plugin_data::<TaskRegistryHandle>() {
                    registry.add_boxed_for::<ScheduledTaskMarker>(boxed_tasks);
                } else {
                    tracing::warn!(
                        controller = std::any::type_name::<C>(),
                        "Scheduled tasks found but no scheduler installed. \
                         Add `.plugin(Scheduler)` before build_state()."
                    );
                }
            }
        }

        // Queue this core's `#[pre_destroy]` disposal hooks — awaited during the
        // async shutdown phase, before the bean disposers (a controller disposes
        // before the beans it injected). Pushed in registration order and
        // reversed once when the ordered async-shutdown list is assembled in
        // `build_inner`, so later-registered controllers dispose first. Skipped
        // entirely for controllers without a `#[pre_destroy]` hook (their
        // `pre_destroy` is the no-op default), avoiding a queued no-op per
        // controller.
        if C::HAS_PRE_DESTROY {
            let core_for_dispose = Arc::clone(&core);
            self.controller_disposers
                .push(Box::new(move || C::pre_destroy(core_for_dispose))
                    as crate::plugin::AsyncShutdownHook);
        }

        // Consumers start later during serve(), but use the same controller
        // core that was constructed above for routes and scheduled tasks.
        self.consumer_registrations
            .push(Box::new(move |state| C::register_consumers(state, core)));

    }

    /// Run the bean scheduled-source hooks (queued by `#[bean]` via
    /// `after_register` → `BeanRegistry::register_scheduled_source`) against
    /// the resolved graph and hand the collected tasks to the scheduler's
    /// task registry. Mirrors the controller path in
    /// [`try_register_controller_unchecked_impl`](Self::try_register_controller_unchecked_impl)
    /// (same marker tag, same missing-scheduler warning).
    ///
    /// Called by `build_state()` right after the typed builder exists — the
    /// deferred plugin actions have run by then, so the `Scheduler` plugin's
    /// `TaskRegistryHandle` is in the plugin data.
    pub(crate) fn collect_bean_scheduled_tasks(
        self,
        sources: Vec<(&'static str, crate::beans::ScheduledSourceHook)>,
    ) -> Self {
        if sources.is_empty() {
            return self;
        }
        match self.get_plugin_data::<TaskRegistryHandle>() {
            Some(registry) => {
                for (_, hook) in sources {
                    registry.add_boxed_for::<ScheduledTaskMarker>(hook(&self.bean_context));
                }
            }
            None => {
                for (bean_name, _) in sources {
                    tracing::warn!(
                        bean = bean_name,
                        "Scheduled tasks found but no scheduler installed. \
                         Add `.plugin(Scheduler)` before build_state()."
                    );
                }
            }
        }
        self
    }

    /// Queue the bean `#[on_start]` hooks (registered by `#[bean]` via
    /// `after_register` → `BeanRegistry::register_on_start`), read from the
    /// resolved graph so pinned test overrides are honoured.
    ///
    /// Called by `build_state()` right after the typed builder exists —
    /// i.e. before controllers register, so bean hooks precede controller
    /// hooks at equal `order`.
    pub(crate) fn collect_bean_on_start(
        mut self,
        sources: Vec<(&'static str, crate::beans::OnStartSourceHook)>,
    ) -> Self {
        for (_, hook) in sources {
            self.on_start_hooks.extend(hook(&self.bean_context));
        }
        self
    }

    /// Queue the bean event-subscriber hooks (queued by `#[bean]` via
    /// `after_register` → `BeanRegistry::register_event_subscriber`) as
    /// consumer registrations, run at server startup (`serve` /
    /// [`build_with_consumers`](Self::build_with_consumers)) — the same point
    /// controller `#[consumer]` methods subscribe. Each hook reads its bean by
    /// type from the retained graph, so pinned test overrides are honoured.
    ///
    /// Called by `build_state()` right after the typed builder exists.
    pub(crate) fn collect_bean_subscribers(
        mut self,
        subscribers: Vec<(&'static str, crate::beans::EventSubscriberHook)>,
    ) -> Self {
        for (_, hook) in subscribers {
            let ctx = Arc::clone(&self.bean_context);
            self.consumer_registrations
                .push(Box::new(move |_state| hook(&ctx)));
        }
        self
    }

    /// Register a raw consumer-registration hook, run once during server
    /// startup (at the same point controller and bean `#[consumer]` methods
    /// subscribe).
    ///
    /// This is the extension point downstream crates use to wire event
    /// subscriptions that aren't controller- or bean-shaped — e.g. the
    /// EventBus↔SSE bridge in `r2e-events`. Combine with
    /// [`bean_context`](Self::bean_context) to resolve the beans the hook
    /// needs.
    pub fn add_consumer_registration<F, Fut>(mut self, f: F) -> Self
    where
        F: FnOnce(T) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.consumer_registrations
            .push(Box::new(move |state| Box::pin(f(state))));
        self
    }

    /// Register a typed metadata consumer.
    ///
    /// At `build()` time, the consumer receives a shared slice of all `M` items
    /// from the [`MetaRegistry`] and returns a `Routes<T>` to merge into the app.
    /// Multiple consumers for the same type can coexist (non-draining).
    ///
    /// # Example
    ///
    /// ```ignore
    /// app.with_meta_consumer::<RouteInfo, _>(|items| {
    ///     openapi_routes::<T>(config, items)
    /// })
    /// ```
    pub fn with_meta_consumer<M, F>(mut self, f: F) -> Self
    where
        M: Any + Send + Sync,
        F: FnOnce(&[M]) -> crate::http::Routes<T> + Send + 'static,
    {
        self.meta_consumers.push(Box::new(move |registry| {
            let items = registry.get_or_empty::<M>();
            f(items)
        }));
        self
    }

    /// Assemble the final `r2e::http::Routes` from all registered routes and layers.
    ///
    /// Startup lifecycle work is NOT run here: consumer registrations AND
    /// controller `#[post_construct]` hooks are dropped. Use
    /// [`build_with_consumers`](Self::build_with_consumers) (or `serve`) when
    /// the app relies on either.
    pub fn build(self) -> crate::http::Routes {
        self.build_inner().routes
    }

    /// Like [`build`](Self::build), but also runs the consumer registrations
    /// (controller and bean `#[consumer]` methods,
    /// [`add_consumer_registration`](Self::add_consumer_registration)
    /// hooks) that `serve()` would run at startup.
    ///
    /// The router-only in-process entry point: event consumers get production
    /// parity without binding a listener, but the app has no lifecycle — the
    /// builder's `on_start` closures (hence `spawn_service`), the serve hooks
    /// and every shutdown hook are skipped. For a real startup with a matching
    /// shutdown — what `TestApp::boot` runs — use
    /// [`BootableApp::start_in_process`](crate::BootableApp::start_in_process).
    pub async fn build_with_consumers(self) -> crate::http::Routes {
        self.try_build_with_consumers()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// [`build_with_consumers`](Self::build_with_consumers) without the panic:
    /// a failing controller `#[post_construct]` or `#[on_start]` comes back as
    /// a [`BootError`](crate::beans::BootError) instead.
    ///
    /// This is what `TestApp::try_boot*` runs on, so a startup-hook failure is
    /// a returned `Err` there — and `TestApp::boot` renders it through the same
    /// app-naming formatter every other boot failure uses.
    pub async fn try_build_with_consumers(
        self,
    ) -> Result<crate::http::Routes, crate::beans::BootError> {
        let built = self.build_inner();
        // Controller `#[post_construct]` runs before consumers (mirroring bean
        // post_construct at `build_state`, which runs before subscribers).
        for pc in built.post_construct_registrations {
            pc.await.map_err(|e| -> crate::beans::BootError {
                format!("Controller #[post_construct] hook failed: {e}").into()
            })?;
        }
        for reg in built.consumer_registrations {
            reg(built.state.clone()).await;
        }
        // `#[on_start]` hooks DO run here (unlike `#[pre_destroy]`, which has no
        // shutdown to fire on): the graph and every controller core exist, which
        // is exactly the contract. `start_in_process` (what `TestApp::boot`
        // boots through) runs the same hooks in the same order, so tests
        // observe production startup behaviour either way. An `Err` aborts the
        // boot, like the controller `#[post_construct]` above.
        for (_, hook) in sort_on_start(built.on_start_hooks) {
            hook().await.map_err(|e| -> crate::beans::BootError {
                format!("#[on_start] hook failed: {e}").into()
            })?;
        }
        // This entry point has no builder `on_start` closures, but it DID run
        // the `#[on_start]` hooks — including `#[on_start(once)]` ones — so the
        // once-flag is consumed here too.
        crate::runtime::dev::mark_once_start_consumed();
        Ok(built.routes)
    }

    fn build_inner(mut self) -> BuiltApp<T> {
        let state = self.state;

        let mut routes = crate::http::Routes::new();

        // Merge all controller / manual routes.
        for r in self.routes {
            routes = routes.merge(r);
        }

        // Invoke meta consumers (e.g. OpenAPI spec builder).
        let meta_registry = self.meta_registry;
        for consumer in self.meta_consumers {
            let consumer_routes = consumer(&meta_registry);
            routes = routes.merge(consumer_routes);
        }

        // Apply the application state.
        let mut app = routes.with_state(state.clone());

        // ── Routes stage ────────────────────────────────────────────────
        // Every controller (app, module and plugin) has registered by now, so
        // a plugin effect queued with `after_routes` sees the complete route
        // metadata whatever the install order — this is what lets OpenAPI be a
        // plain `.plugin()` instead of "install me last". Routers a Routes
        // effect registers are merged BEFORE the custom layers below, so they
        // pick up the same middleware stack controller routes do.
        if !self.shared.routes_effects.is_empty() {
            let mut rctx = crate::plugin::RoutesContext::new(
                meta_registry.get_or_empty::<crate::di::meta::RouteInfo>(),
                &mut self.shared.plugin_data,
                &self.bean_context,
                self.shared.config.as_ref(),
            );
            for effect in std::mem::take(&mut self.shared.routes_effects) {
                effect(&mut rctx);
            }
            for r in rctx.into_routers() {
                // A plugin router with a fallback (the SPA shell) against one
                // the application registered: say which, instead of letting
                // the backend panic on the merge.
                if r.has_custom_fallback() && app.has_custom_fallback() {
                    let first = self
                        .shared
                        .fallback_origin
                        .as_ref()
                        .map_or("a router registered by a plugin", |o| o.label());
                    panic!(
                        "{}",
                        super::two_fallbacks_message(first, "a router registered by a plugin")
                    );
                }
                app = app.merge(r);
            }
        }

        // The application error envelope (`error_projection::<E>()`), read
        // once here for every framework responder: the two catch-panic slots
        // and the router's 404/405 below. `HttpError` when none was installed.
        let projector = self
            .bean_context
            .try_get::<crate::ErrorProjector>();
        // A hand-written router's fallback answers every unmatched request in
        // its own format. With an application envelope installed, that is a
        // second wire shape for 404s — legitimate (a proxy, a legacy backend),
        // but never something to discover in production.
        if projector.is_some()
            && let Some(origin) = self.shared.fallback_origin.as_ref().filter(|o| o.is_raw())
        {
            tracing::warn!(
                fallback = origin.label(),
                "unmatched requests are answered by a hand-written router fallback, outside \
                 the application's error envelope (`error_projection`): nest that router \
                 under a prefix to scope its fallback, or answer through a controller \
                 `#[fallback]`"
            );
        }
        let projector = projector.unwrap_or_default();

        // Framework 404/405 in the envelope — after every route, controller
        // `#[fallback]` and Routes-stage router has been merged (a custom
        // fallback keeps winning; routes merged later would miss the 405),
        // and before the layers, so both responses cross the same middleware
        // stack as a routed request. See `layers::framework_fallbacks`.
        app = crate::runtime::layers::framework_fallbacks(app, &projector);

        // Catch panics BELOW every layer added via `add_layer` (tracing,
        // metrics, CORS, the app's own). This is the slot that makes a
        // panicking handler observable: the unwind is converted to a 500
        // *here*, and that 500 then travels back out through the
        // instrumentation like any other error response — `request completed`
        // at 500, RED series incremented, `x-request-id` echoed. Installed
        // outside them instead (where it used to live, and where a bare net
        // still sits — see below), the unwind would skip all of that and the
        // request span guard would already be dropped, so the error line
        // could not carry `request_id`. See `runtime::panic`.
        let panic_hook = self.shared.panic_hook.get();
        app = app.layer(crate::runtime::layers::catch_panic_layer_with(
            panic_hook.clone(),
            projector.clone(),
        ));

        // Apply layers band by band, innermost first (`App` … `Trace`); the
        // sort is stable, so registration order holds within a band (later =
        // outer). A layer's position is thus a property of what it *is*, not
        // of where the app wrote `.plugin(..)` — see `LayerSlot`. Layers added
        // via `Routes::layer` run after routing, so they observe `MatchedPath`
        // (and any controller `#[fallback]`) on the routed request.
        let mut layers = self.shared.custom_layers;
        layers.sort_by_key(|(slot, _)| slot.rank());
        for (_, layer_fn) in layers {
            app = layer_fn(app);
        }

        // Install trailing-slash normalization as a genuine pre-routing URI
        // rewrite: `/users/1/` is trimmed to `/users/1` BEFORE routing, so
        // the meaningful routing happens once and `MatchedPath` reaches every
        // layer applied above (metrics, tracing) — unlike a fallback
        // re-dispatch, which routes twice and hides the match from outer
        // instrumentation. See `layers::normalize_path_router` for the
        // wrap-and-re-embed mechanics and its caveats.
        if self.shared.normalize_path {
            app = crate::runtime::layers::normalize_path_router(app);
        }

        // Last-resort net, outermost: a panic raised by one of the layers
        // above (or by the pre-routing rewrite) never reaches the inner slot,
        // and would otherwise kill the connection task with no response at
        // all. It never fires for a handler panic — the inner layer already
        // turned that into a plain 500 — so a panic still produces exactly
        // one error line. Its report carries no route: from out here routing
        // has not happened.
        app = app.layer(crate::runtime::layers::catch_panic_layer_with(
            panic_hook, projector,
        ));

        // Transport-level wraps go outside EVERYTHING HTTP-shaped (custom
        // layers and catch-panic included): a multiplexer's non-HTTP branch
        // must never cross HTTP middleware — a JSON 500 is garbage to a gRPC
        // client. See `DeferredContext::wrap_router`.
        for wrap in self.shared.router_wraps {
            app = wrap(app);
        }

        // Hand the resolved bean graph to the router — OUTERMOST, so it covers
        // every route the assembly produced: controller routes, routes a plugin
        // mounted through `add_layer` (added *after* the state layer, so an
        // earlier install point would miss them), and whatever a transport wrap
        // dispatches to. Beans reach the graph through a WEAK `GraphHandle` (a
        // strong one would be a cycle that never frees anything — one leaked
        // graph per dev-reload cycle), so the router is what keeps it alive: the
        // `Arc` rides each request future and its response body, so a
        // `GraphHandle` inside a bean resolves for as long as anything derived
        // from this router is in flight, and the whole graph drops once nothing
        // is. Pure pass-through — see `layers::GraphKeepAlive`.
        app = app.layer(crate::runtime::layers::graph_keep_alive(Arc::clone(
            &self.bean_context,
        )));

        // Assemble the single ordered async-shutdown list, drained back-to-front
        // of the shutdown sequence: plugin async hooks, then controller
        // `#[pre_destroy]` hooks, then bean `#[pre_destroy]` disposers — so a
        // controller disposes before the beans it injected. Controller disposers
        // were pushed in registration order; reverse them here (the single
        // assembly point) so later-registered controllers dispose first. Bean
        // disposers already arrive in reverse registration order (applied during
        // graph resolution).
        let mut async_shutdown_hooks = self.plugin_async_shutdown_hooks;
        let mut controller_disposers = self.controller_disposers;
        controller_disposers.reverse();
        async_shutdown_hooks.extend(controller_disposers);
        async_shutdown_hooks.extend(self.bean_disposers);

        BuiltApp {
            routes: app,
            startup_hooks: self.startup_hooks,
            shutdown_hooks: self.shutdown_hooks,
            drain_hooks: self.drain_hooks,
            consumer_registrations: self.consumer_registrations,
            post_construct_registrations: self.post_construct_registrations,
            on_start_hooks: self.on_start_hooks,
            serve_hooks: self.serve_hooks,
            plugin_shutdown_hooks: self.plugin_shutdown_hooks,
            async_shutdown_hooks,
            post_drain_async_hooks: self.plugin_post_drain_async_hooks,
            plugin_data: self.shared.plugin_data,
            state,
            shutdown_grace_period: self.shared.shutdown_grace_period,
            // Builder call > `server.drain-timeout` > 30s default.
            drain_timeout: crate::runtime::drain::resolve_drain_timeout(
                self.shared.drain_timeout,
                self.shared.config.as_ref(),
            ),
        }
    }

    /// Build the application without starting the server.
    ///
    /// Returns a [`PreparedApp`] that holds the assembled router, state,
    /// hooks, and address. Call [`.run()`](PreparedApp::run) on it to
    /// start listening, or inspect the router for testing.
    ///
    /// Separating preparation from serving enables hot-reload:
    /// - `prepare()` can be called inside the hot-patched closure
    /// - The setup that produces beans/config stays outside
    pub fn prepare(self, addr: &str) -> PreparedApp<T> {
        #[cfg(feature = "dev-reload")]
        let this = self.apply_dev_reload();
        #[cfg(not(feature = "dev-reload"))]
        let this = self;

        #[cfg(feature = "quic")]
        let quic_server_config = this.shared.config.as_ref().and_then(|config| {
            let port = config.try_get::<u16>("server.quic.port")?;
            let cert_path = config.try_get::<String>("server.quic.cert").or_else(|| {
                tracing::error!("server.quic.port is set but server.quic.cert is missing");
                None
            })?;
            let key_path = config.try_get::<String>("server.quic.key").or_else(|| {
                tracing::error!("server.quic.port is set but server.quic.key is missing");
                None
            })?;
            let host = config
                .try_get::<String>("server.host")
                .unwrap_or_else(|| "0.0.0.0".into());
            let addr_str = format!("{host}:{port}");
            let bind_addr: std::net::SocketAddr = addr_str.parse().ok().or_else(|| {
                tracing::error!(addr = %addr_str, "Invalid QUIC bind address");
                None
            })?;
            match crate::http::quic::build_server_config_from_files(&cert_path, &key_path) {
                Ok(server_config) => Some((bind_addr, server_config)),
                Err(e) => {
                    tracing::error!(error = %e, "Failed to load QUIC TLS config");
                    None
                }
            }
        });

        #[cfg(feature = "quic")]
        let quic_alt_svc_max_age = this
            .shared
            .config
            .as_ref()
            .and_then(|c| c.try_get::<u32>("server.quic.alt_svc_max_age"))
            .unwrap_or(3600);

        let tcp_nodelay = this
            .shared
            .config
            .as_ref()
            .and_then(|c| c.try_get::<bool>("server.tcp_nodelay"))
            .unwrap_or(true);

        // Parse `server.workers` (SO_REUSEPORT sharding). Parsing happens here
        // (like `tcp_nodelay`) but `prepare()` is infallible, so the result —
        // including parse errors for invalid values like 0 or unknown strings —
        // is carried on `PreparedApp` and surfaced at `run()` time.
        let workers = crate::runtime::sharded::parse_workers(this.shared.config.as_ref());
        let per_worker_services = this.shared.per_worker_services.clone();

        // Worker-set resolution mirrors the stop handle: a `WorkerSet` bean
        // from the graph (so `.provide(WorkerSet::new())` is enough to read
        // worker lifecycle/metrics from beans and `WorkerHealth`), else a
        // detached one. Sized now so readers see `workers()` before serving.
        let worker_set = this
            .bean_context
            .try_get::<crate::runtime::worker_set::WorkerSet>()
            .unwrap_or_default();
        if let Ok(Some(n)) = workers {
            worker_set.configure(n);
        }

        // Stop-handle resolution: explicit `with_stop_handle` wins, then a
        // `StopHandle` bean from the graph (so `.provide(stop.clone())` alone
        // is enough to wire an admin stop endpoint — a provided-but-unwired
        // handle would be a silent no-op), then a fresh handle.
        let stop_handle = this
            .shared
            .stop_handle
            .clone()
            .or_else(|| this.bean_context.try_get::<StopHandle>())
            .unwrap_or_default();

        // Serve-scope graph ownership: `PreparedApp` holds a strong reference
        // for the whole serving lifecycle, because the router (and its
        // `GraphKeepAlive` layer) is dropped as soon as the serve future
        // completes — before tracked handles and shutdown hooks run. See
        // `PreparedApp::graph`.
        let graph = Arc::clone(&this.bean_context);

        let BuiltApp {
            routes,
            startup_hooks,
            shutdown_hooks,
            drain_hooks,
            consumer_registrations,
            post_construct_registrations,
            on_start_hooks,
            serve_hooks,
            plugin_shutdown_hooks,
            async_shutdown_hooks,
            post_drain_async_hooks,
            plugin_data,
            state,
            shutdown_grace_period,
            drain_timeout,
        } = this.build_inner();

        #[cfg(feature = "quic")]
        let routes = if let Some((ref quic_addr, _)) = quic_server_config {
            crate::http::quic::apply_alt_svc(routes, quic_addr.port(), quic_alt_svc_max_age)
        } else {
            routes
        };

        PreparedApp {
            routes,
            state,
            graph,
            addr: addr.to_string(),
            startup_hooks,
            shutdown_hooks,
            drain_hooks,
            stop_handle,
            consumer_registrations,
            post_construct_registrations,
            on_start_hooks,
            serve_hooks,
            plugin_shutdown_hooks,
            async_shutdown_hooks,
            post_drain_async_hooks,
            plugin_data,
            shutdown_grace_period,
            drain_timeout,
            tcp_nodelay,
            workers,
            per_worker_services,
            worker_set,
            #[cfg(feature = "quic")]
            quic_server_config,
        }
    }

    /// Build the application and start serving on the given address.
    ///
    /// Runs startup hooks before listening, and shutdown hooks after
    /// graceful shutdown completes. Equivalent to `.prepare(addr).run().await`.
    pub async fn serve(self, addr: &str) -> Result<(), crate::beans::BootError> {
        self.prepare(addr).run().await
    }

    /// Build the application and start serving, reading `server.host` and
    /// `server.port` from the configuration.
    ///
    /// Falls back to `0.0.0.0:3000` when no config is loaded or the keys
    /// are absent.
    pub async fn serve_auto(self) -> Result<(), crate::beans::BootError> {
        let addr = match &self.shared.config {
            Some(config) => {
                let host = config
                    .get::<String>("server.host")
                    .unwrap_or_else(|_| "0.0.0.0".into());
                let port = config.get::<u16>("server.port").unwrap_or(3000);
                format!("{host}:{port}")
            }
            None => "0.0.0.0:3000".into(),
        };
        self.prepare(&addr).run().await
    }
}

/// Output of [`AppBuilder::build_inner`]: the assembled router plus everything
/// the serving layer needs (hooks, state, plugin data).
///
/// Internal — `build()` keeps only the router, `prepare()` lifts the rest into
/// a [`PreparedApp`] together with the address and server tuning options.
struct BuiltApp<T: Clone + Send + Sync + 'static> {
    routes: crate::http::Routes,
    startup_hooks: Vec<StartupHook<T>>,
    shutdown_hooks: Vec<ShutdownHook<T>>,
    drain_hooks: Vec<DrainHook<T>>,
    consumer_registrations: Vec<ConsumerReg<T>>,
    post_construct_registrations: Vec<PostConstructReg>,
    /// `#[on_start]` hooks from beans and controller cores, unsorted (sorted
    /// once at run time by [`sort_on_start`]).
    on_start_hooks: Vec<OnStartReg>,
    serve_hooks: Vec<ServeHook>,
    plugin_shutdown_hooks: Vec<Box<dyn FnOnce() + Send>>,
    /// Single ordered async-shutdown list: plugin async hooks ++ controller
    /// `#[pre_destroy]` hooks ++ bean `#[pre_destroy]` disposers. Assembled once
    /// in `build_inner` and drained in order during the async shutdown phase.
    async_shutdown_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    /// Plugin hooks awaited after the HTTP drain, the tracked-handle join and
    /// the after-drain services, before `on_stop`.
    post_drain_async_hooks: Vec<crate::plugin::AsyncShutdownHook>,
    plugin_data: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    state: T,
    shutdown_grace_period: Option<Duration>,
    drain_timeout: Option<Duration>,
}

/// Sort the collected `#[on_start]` hooks by their declared `order`, ascending.
///
/// `sort_by_key` is a **stable** sort, so hooks sharing an order keep
/// registration order: bean hooks (collected at `build_state()`) before
/// controller hooks (collected as controllers register), each group in
/// declaration order.
pub(super) fn sort_on_start(mut hooks: Vec<OnStartReg>) -> Vec<OnStartReg> {
    hooks.sort_by_key(|(order, _)| *order);
    hooks
}
