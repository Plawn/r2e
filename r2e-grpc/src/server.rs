use r2e_core::plugin::{PluginBuildContext, PluginBuildError};
use r2e_core::Plugin;

use crate::multiplex::MultiplexService;
use crate::registry::{DuplicateService, GrpcServiceRegistry, RegisteredServices, ServedServices};

/// Transport mode for the gRPC server — chosen by [`GrpcServer::on_port`] /
/// [`GrpcServer::multiplexed`], readable by a dependent plugin through
/// [`GrpcMarker::transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrpcTransport {
    /// Run gRPC on a separate port (e.g., HTTP on :3000, gRPC on :50051).
    /// Carries the address as it was given to [`GrpcServer::on_port`] (not
    /// resolved: `"127.0.0.1:0"` stays `:0`).
    SeparatePort(String),
    /// Multiplex gRPC and HTTP on a single port, using content-type detection.
    Multiplexed,
}

/// gRPC server plugin for R2E.
///
/// Install as a `Plugin` before `build_state()`. The plugin stores a
/// [`GrpcServiceRegistry`] that `register_grpc_service` fills with built
/// services, and drains it once at serve time:
///
/// - **Separate port** ([`GrpcServer::on_port`]): a serve hook spawns a tonic
///   server on the configured address alongside the HTTP server, with
///   graceful shutdown tied to the app's shutdown sequence.
/// - **Multiplexed** ([`GrpcServer::multiplexed`]): the accumulated gRPC
///   routes are wrapped around the HTTP router via [`MultiplexService`], so
///   `content-type: application/grpc*` requests on the HTTP port are served
///   by tonic. gRPC requires HTTP/2; plaintext clients must use h2c prior
///   knowledge (tonic's default), which the HTTP server accepts.
///
/// # Example
///
/// ```ignore
/// use r2e_grpc::GrpcServer;
///
/// AppBuilder::new()
///     .plugin(GrpcServer::on_port("0.0.0.0:50051"))
///     // or: .plugin(GrpcServer::multiplexed())
///     .build_state()
///     .await
///     .register_grpc_service::<UserGrpcService>()
///     .serve("0.0.0.0:3000")
/// ```
pub struct GrpcServer {
    transport: GrpcTransport,
    /// `Some(extra descriptor sets)` when reflection is enabled — one field
    /// carries both the on/off state and the plugin-level extras, so they
    /// cannot desync.
    #[cfg(feature = "reflection")]
    reflection: Option<Vec<&'static [u8]>>,
    /// `Some(cors)` when the multiplexed transport should serve grpc-web
    /// through a `tonic-web` arm, with that CORS policy in front of it.
    #[cfg(feature = "web")]
    grpc_web: Option<tower_http::cors::CorsLayer>,
}

impl GrpcServer {
    fn new(transport: GrpcTransport) -> Self {
        Self {
            transport,
            #[cfg(feature = "reflection")]
            reflection: None,
            #[cfg(feature = "web")]
            grpc_web: None,
        }
    }

    /// Create a gRPC server plugin that listens on a separate port.
    pub fn on_port(addr: impl Into<String>) -> Self {
        Self::new(GrpcTransport::SeparatePort(addr.into()))
    }

    /// Create a gRPC server plugin that multiplexes with HTTP on the same port.
    pub fn multiplexed() -> Self {
        Self::new(GrpcTransport::Multiplexed)
    }

    /// Serve grpc-web (`application/grpc-web*`, binary and `-text`, over
    /// HTTP/1.1 and HTTP/2) on the multiplexed port, translated by
    /// `tonic-web`, with [`web::default_cors`](crate::multiplex::web::default_cors)
    /// in front of it (any origin, gRPC status trailers exposed) so browser
    /// clients work without any other CORS setup. Use
    /// [`with_grpc_web_cors`](Self::with_grpc_web_cors) to bring your own
    /// policy.
    ///
    /// Only meaningful with [`multiplexed`](Self::multiplexed); on the
    /// separate-port transport it is ignored with a boot warning. Requires
    /// the `web` feature on `r2e-grpc` (`grpc-web` on the `r2e` facade).
    #[cfg(feature = "web")]
    pub fn with_grpc_web(self) -> Self {
        self.with_grpc_web_cors(crate::multiplex::web::default_cors())
    }

    /// Like [`with_grpc_web`](Self::with_grpc_web), with an explicit CORS
    /// policy for the grpc-web arm. It also answers grpc-web preflights
    /// (`OPTIONS` naming `x-grpc-web`), so remember to allow `POST`, the
    /// `content-type` / `x-grpc-web` / `x-user-agent` / `grpc-timeout`
    /// request headers, and to expose `grpc-status` / `grpc-message` /
    /// `grpc-status-details-bin`.
    #[cfg(feature = "web")]
    pub fn with_grpc_web_cors(mut self, cors: tower_http::cors::CorsLayer) -> Self {
        self.grpc_web = Some(cors);
        self
    }

    /// Enable gRPC server reflection (v1 + v1alpha), served alongside the
    /// registered services on both transports.
    ///
    /// The reflection service answers from the encoded file descriptor sets
    /// collected at registration: each `register_grpc_service` contributes
    /// its service's set when the service declares one
    /// (`#[grpc_routes(..., descriptor = proto::FILE_DESCRIPTOR_SET)]`), and
    /// [`with_reflection_descriptor`](Self::with_reflection_descriptor) adds
    /// explicit extra sets.
    ///
    /// Reflection is only installed when at least one gRPC service is
    /// registered — with no services there is no gRPC server (and nothing
    /// true to advertise).
    ///
    /// Requires the `reflection` feature on `r2e-grpc` (`grpc-reflection` on
    /// the `r2e` facade) — without it this method does not exist, so a
    /// misconfigured build fails at compile time.
    #[cfg(feature = "reflection")]
    pub fn with_reflection(mut self) -> Self {
        self.reflection.get_or_insert_with(Vec::new);
        self
    }

    /// Enable gRPC server reflection and register an extra encoded
    /// `FileDescriptorSet` — the bytes emitted by `tonic_prost_build`'s
    /// `file_descriptor_set_path` (typically included via
    /// `tonic::include_file_descriptor_set!`).
    ///
    /// Use this for descriptor sets not carried by a registered service
    /// (e.g. when a service omits the `descriptor` argument of
    /// `#[grpc_routes]`). May be called multiple times; duplicates are
    /// stored once.
    #[cfg(feature = "reflection")]
    pub fn with_reflection_descriptor(mut self, descriptor_set: &'static [u8]) -> Self {
        crate::registry::push_unique(self.reflection.get_or_insert_with(Vec::new), descriptor_set);
        self
    }
}

impl Plugin for GrpcServer {
    /// GrpcServer doesn't provide meaningful beans — it uses `GrpcMarker` as a
    /// placeholder. The real coordination happens via `GrpcServiceRegistry` in
    /// plugin_data.
    type Provided = (GrpcMarker,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: Self::Deps,
        _config: Option<Self::Config>,
        ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        let registry = GrpcServiceRegistry::new();
        let transport = self.transport;
        let served = ServedServices::new(
            registry.clone(),
            #[cfg(feature = "reflection")]
            self.reflection,
        );
        let marker = GrpcMarker {
            served: served.clone(),
            transport: transport.clone(),
        };
        #[cfg(feature = "web")]
        let grpc_web = self.grpc_web;

        // Store the registry for register_grpc_service to find.
        ctx.store_data(registry);

        match transport {
            GrpcTransport::SeparatePort(addr) => {
                #[cfg(feature = "web")]
                if grpc_web.is_some() {
                    tracing::warn!(
                        "GrpcServer::with_grpc_web is only honoured by the multiplexed \
                         transport; the separate-port gRPC server serves native gRPC only"
                    );
                }
                // Drain the registry when the server starts and spawn the
                // tonic server next to the HTTP one. Serve hooks run before
                // the HTTP listener binds. The task observes the app
                // shutdown token as its graceful-shutdown signal, and its
                // handle is tracked so the shutdown phase awaits the gRPC
                // drain (concurrent with the HTTP drain, bounded by the
                // shutdown grace period) instead of exiting mid-drain.
                //
                // `on_serve_each_cycle`, not `on_serve`: under `r2e dev` a
                // hot patch drops the previous `run()`, which cancels that
                // cycle's token and stops this task, while plain serve hooks
                // are skipped on the rebuilt cycle — the rebuilt registry was
                // never drained and the gRPC port went silent (task #997).
                // Re-running the hook each cycle, with the listener bound
                // through the dev listener store, keeps the port answering
                // with the freshly registered services.
                ctx.on_serve_each_cycle(move |serve_ctx| {
                    let Some(services) = served.drain() else {
                        tracing::warn!(
                            "GrpcServer::on_port is installed but no gRPC service was \
                             registered; not starting the gRPC server"
                        );
                        return;
                    };
                    let RegisteredServices { routes, names, .. } = services;
                    // Bind explicitly (instead of tonic's internal bind) so
                    // the resolved address — including an OS-assigned port
                    // for `:0` — is logged, and so the socket carries over
                    // between hot-patch cycles. The bind is async (DNS may
                    // block), so it runs inside the tracked task.
                    let bind = serve_ctx.bind_tcp("grpc", addr.as_str());
                    let shutdown = serve_ctx.shutdown_token();
                    serve_ctx.track_named("grpc server", async move {
                        let bound = match bind.await {
                            Ok(bound) => bound,
                            Err(e) => {
                                tracing::error!(
                                    addr = %addr, error = %e,
                                    "Failed to bind gRPC listener; gRPC server NOT started"
                                );
                                return;
                            }
                        };
                        // Stop accepting on shutdown OR when the next dev
                        // cycle takes the socket over: the incoming stream
                        // checks that before every accept and, once ended,
                        // releases the socket to the next holder — which is
                        // waiting for exactly that in its `bind_tcp`. The
                        // same signal doubles as tonic's graceful-shutdown
                        // trigger so in-flight requests drain either way.
                        let stop = bound.stop_signal(shutdown.clone());
                        let incoming = bound.into_incoming(shutdown);
                        match incoming.local_addr() {
                            Ok(local) => tracing::info!(
                                addr = %local, services = ?names,
                                "R2E gRPC server listening"
                            ),
                            Err(e) => tracing::warn!(
                                error = %e,
                                "Could not read gRPC listener local address"
                            ),
                        }
                        if let Err(e) = tonic::transport::Server::builder()
                            .add_routes(routes)
                            .serve_with_incoming_shutdown(incoming, stop)
                            .await
                        {
                            tracing::error!(error = %e, "gRPC server error");
                        }
                        tracing::debug!("gRPC server stopped");
                    });
                });
            }
            GrpcTransport::Multiplexed => {
                // Wrap the assembled HTTP router: gRPC requests (by
                // content-type) go to the accumulated tonic routes, all
                // others to the original router. `wrap_router` (NOT
                // `add_layer`) puts the multiplexer OUTSIDE every HTTP
                // layer — including other plugins' middleware and the
                // catch-panic layer — regardless of plugin install order,
                // so gRPC streams never cross HTTP-shaped middleware.
                // Wraps run at build time, after every
                // `register_grpc_service` call filled the registry.
                // Graceful shutdown rides the HTTP server's.
                ctx.wrap_router(move |router| match served.drain() {
                    Some(services) => {
                        let RegisteredServices { routes, names, .. } = services;
                        tracing::info!(
                            services = ?names,
                            "Multiplexing gRPC services onto the HTTP port \
                             (content-type routing)"
                        );
                        #[cfg(feature = "web")]
                        if let Some(cors) = grpc_web {
                            tracing::info!(
                                "grpc-web enabled on the multiplexed port (tonic-web arm, \
                                 HTTP/1.1 + HTTP/2, binary and -text)"
                            );
                            let web =
                                crate::multiplex::web::grpc_web_arm(routes.clone().prepare(), cors);
                            let mux =
                                MultiplexService::new(routes.prepare(), router).with_grpc_web(web);
                            return r2e_core::http::Routes::new().fallback_service(mux);
                        }
                        // Said once at boot so it is not a surprise at the
                        // first browser call: without a grpc-web arm,
                        // `application/grpc-web*` requests are answered
                        // with 415, not proxied.
                        tracing::warn!(
                            "{} — `application/grpc-web*` requests are answered with \
                             415 Unsupported Media Type. Enable it with \
                             `GrpcServer::multiplexed().with_grpc_web()` (feature \
                             `grpc-web`), use a native gRPC client, or put a grpc-web \
                             proxy (Envoy, …) in front.",
                            crate::multiplex::GRPC_WEB_UNSUPPORTED
                        );
                        let mux = MultiplexService::new(routes.prepare(), router);
                        r2e_core::http::Routes::new().fallback_service(mux)
                    }
                    None => {
                        tracing::warn!(
                            "GrpcServer::multiplexed is installed but no gRPC service \
                             was registered; serving HTTP only"
                        );
                        router
                    }
                });
            }
        }

        Ok((marker,))
    }
}

/// The bean the `GrpcServer` plugin provides: proof that the plugin is
/// installed, and a dependent plugin's handle on the gRPC server.
///
/// Applications rarely name it. A **plugin** that ships gRPC services lists it
/// in its `Deps` — which makes "`GrpcServer` is not installed" a compile error
/// and orders the two builds — then adds its services with
/// [`add_service`](Self::add_service) and reads the transport the application
/// picked with [`transport`](Self::transport):
///
/// ```ignore
/// impl Plugin for Connectors {
///     type Provided = ();
///     type Deps = (GrpcMarker,);
///     type Config = ();
///     type Controllers = ();
///
///     async fn build(
///         self,
///         (grpc,): Self::Deps,
///         _config: Option<Self::Config>,
///         _ctx: &mut PluginBuildContext,
///     ) -> Result<Self::Provided, PluginBuildError> {
///         if *grpc.transport() != GrpcTransport::Multiplexed {
///             return Err("Connectors needs GrpcServer::multiplexed()".into());
///         }
///         grpc.add_service(ConnectorServer::<Impl>::NAME, None, |routes| {
///             routes.add_service(ConnectorServer::new(Impl))
///         })?;
///         Ok(())
///     }
/// }
/// ```
///
/// **Unconstructible outside this crate** (the private fields are deliberate):
/// module `RequiredPlugins` are verified by checking a plugin's provisions
/// against the provision list, so a marker anyone could `.provide(..)` would
/// let `#[module(grpc_services(..))]` compile with no `GrpcServer` installed
/// and no registry to register into. Sealing it makes
/// "`grpc_services(..)` without `.plugin(GrpcServer::..)` is a compile error"
/// exact rather than merely conventional.
///
/// It also carries the plugin's view of the registered services, which
/// `r2e-test` reads to call them in-process (`TestApp::grpc`).
#[derive(Clone)]
pub struct GrpcMarker {
    served: ServedServices,
    transport: GrpcTransport,
}

impl GrpcMarker {
    /// Add an already-built tonic service to the gRPC server — the raw
    /// counterpart of `register_grpc_service`, for a plugin that depends on
    /// `GrpcMarker`.
    ///
    /// `name` is the gRPC service's full name (`NamedService::NAME`, e.g.
    /// `greeter.Greeter`), `descriptor` its encoded file descriptor set for
    /// reflection (if any), and `add` receives the accumulated
    /// [`Routes`](tonic::service::Routes) and returns it with the service
    /// added. Because `add` owns the whole route collection it can also mount
    /// the service under a path prefix, by nesting a router (multiplexed
    /// transport; the client then sets the prefix as its origin path):
    ///
    /// ```ignore
    /// grpc.add_service(ConnectorServer::<Impl>::NAME, None, |routes| {
    ///     let nested = Routes::new(ConnectorServer::new(Impl)).into_axum_router();
    ///     routes.into_axum_router().nest("/acme", nested).into()
    /// })?;
    /// // served at /acme/connector.ConnectorService/<Method>
    /// ```
    ///
    /// # When to call it
    ///
    /// From the plugin's `build` or from an `after_routes` effect. Both run
    /// before either transport takes the services (the multiplexed transport
    /// at the Finalize stage, the separate port when the server starts), in
    /// either plugin install order. A service added **later** — from a serve
    /// hook, say — is not served; that is logged as a warning.
    ///
    /// # Errors
    ///
    /// A service name is registered once, whoever registers it
    /// (`register_grpc_service`, a module's `grpc_services(..)`, another
    /// plugin). A second registration returns [`DuplicateService`] and changes
    /// nothing — `add` is not called.
    ///
    /// # What does not apply
    ///
    /// The service is served as given: R2E guards (`#[roles]`, `#[guard]`),
    /// identity extraction and `#[intercept]` are generated by
    /// `#[grpc_routes]` and do **not** run on a raw service. Authenticate
    /// inside the service (or with a tonic interceptor) if it needs it.
    pub fn add_service<F>(
        &self,
        name: &'static str,
        descriptor: Option<&'static [u8]>,
        add: F,
    ) -> Result<(), DuplicateService>
    where
        F: FnOnce(tonic::service::Routes) -> tonic::service::Routes,
    {
        self.served.add_service(name, descriptor, add)
    }

    /// The transport the application installed the gRPC server with:
    /// multiplexed on the HTTP port, or on a port of its own.
    pub fn transport(&self) -> &GrpcTransport {
        &self.transport
    }

    /// The routes the plugin serves (or would serve, for an app that was never
    /// served) and their service names, reflection included — `None` when no
    /// service is registered. Nothing is consumed.
    #[doc(hidden)] // the seam `r2e-test`'s in-process gRPC channel is built on
    pub fn served_routes(&self) -> Option<(tonic::service::Routes, Vec<&'static str>)> {
        self.served.current()
    }
}

/// Fold the reflection services (v1 + v1alpha, both for client compatibility:
/// older `grpcurl` speaks v1alpha only) into the drained service set, fed by
/// the descriptor sets collected at registration plus the plugin-level extras.
/// A no-op when reflection is disabled (`None`).
///
/// Panics when a registered descriptor set fails to decode: reflection was
/// explicitly requested, so broken bytes fed to `descriptor = ...` /
/// `with_reflection_descriptor` are a build-pipeline misconfiguration that
/// must fail startup loudly, not degrade into a silently reflection-less
/// server. Both call sites run at startup, before any traffic.
#[cfg(feature = "reflection")]
#[doc(hidden)] // exposed for the non-regression test in tests/reflection.rs (task #1037)
pub fn apply_reflection(
    mut services: RegisteredServices,
    reflection: &Option<Vec<&'static [u8]>>,
) -> RegisteredServices {
    let Some(extra_descriptors) = reflection else {
        return services;
    };
    for descriptor in extra_descriptors {
        crate::registry::push_unique(&mut services.descriptors, descriptor);
    }
    if services.descriptors.is_empty() {
        tracing::warn!(
            "gRPC reflection is enabled but no file descriptor set was registered \
             (no `#[grpc_routes(..., descriptor = ...)]` service and no \
             `with_reflection_descriptor` call); reflection will only expose the \
             reflection service itself"
        );
    }

    let v1 = reflection_builder(&services.descriptors)
        .build_v1()
        .expect(
            "gRPC reflection: a registered file descriptor set failed to decode — check the \
             bytes passed to `#[grpc_routes(..., descriptor = ...)]` / \
             `with_reflection_descriptor` (must be `tonic_prost_build` \
             `file_descriptor_set_path` output)",
        );
    let v1alpha = reflection_builder(&services.descriptors)
        .build_v1alpha()
        .expect("gRPC reflection: v1alpha build failed on descriptor sets v1 accepted");
    services.routes = services.routes.add_service(v1).add_service(v1alpha);
    services.names.push("grpc.reflection.v1.ServerReflection");
    services
        .names
        .push("grpc.reflection.v1alpha.ServerReflection");
    services
}

/// Builds one reflection builder with every registered descriptor set.
///
/// `#[inline(never)]` is load-bearing, not a style choice: on Linux targets,
/// rustc 1.94–1.96.1 (LLVM) miscompiles two inlined back-to-back
/// `Builder::configure()` + register chains — the second builder's descriptor
/// `Vec` ends up aliasing the first builder's buffer, which `build_v1()` has
/// already freed, and startup dies with a silent SIGSEGV inside
/// `FileDescriptorSet::decode` (task #1037; fixed upstream in Rust 1.97.1).
/// Keeping each builder's construction behind an opaque call boundary defeats
/// the bad optimization (`std::hint::black_box` does NOT). Do not re-inline
/// this into `apply_reflection` while toolchains ≤ 1.96 are in the support
/// window.
#[cfg(feature = "reflection")]
#[inline(never)]
fn reflection_builder(
    descriptors: &[&'static [u8]],
) -> tonic_reflection::server::Builder<'static> {
    let mut builder = tonic_reflection::server::Builder::configure();
    for descriptor in descriptors {
        builder = builder.register_encoded_file_descriptor_set(descriptor);
    }
    builder
}
