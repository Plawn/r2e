use crate::builder::AppBuilder;
use crate::type_list::TNil;

// ── Module endpoints (non-HTTP transports) ──────────────────────────────────
//
// The generic hook the ticket-989 design hangs on. r2e-grpc depends on
// r2e-core, never the reverse, so r2e-core cannot name a gRPC service: it
// declares the two halves of the contract (type-level deps, value-level
// registration) and the transport crate implements them for its own wrapper
// type. Orphan rules force that wrapper (`ModuleGrpcServices<(S0, S1, ..)>`)
// — a foreign trait cannot be implemented for a bare tuple of type
// parameters.

/// The type-level half of a module's [`Endpoints`](FeatureModule::Endpoints):
/// the aggregated dependency list, used for the module-scope check at
/// `register_module`.
///
/// Implemented by transport crates for their endpoint-set wrapper (e.g.
/// `r2e_grpc::ModuleGrpcServices<(S0, S1)>`), and here for `()` (no
/// endpoints). Independent of the application state type, because
/// `register_module` runs in the `NoState` phase — exactly like
/// [`ControllerDepsList`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid `Endpoints` set for a feature module",
    label = "not a module endpoint set",
    note = "`FeatureModule::Endpoints` must be `()` or a transport crate's endpoint-set type, e.g. `r2e_grpc::ModuleGrpcServices<(MyGrpcService,)>`",
    note = "`#[module(grpc_services(MyGrpcService))]` generates it"
)]
pub trait ModuleEndpointSet {
    /// Concatenation of every endpoint's
    /// [`EndpointDeps::Deps`](crate::controller::EndpointDeps::Deps) — core
    /// `#[inject]` deps plus every decorator site's, so the module-scope check
    /// covers interceptors too.
    type Deps;
}

impl ModuleEndpointSet for () {
    type Deps = TNil;
}

/// The value-level half of a module's [`Endpoints`](FeatureModule::Endpoints):
/// registers them into the typed builder at `build_state()`.
///
/// Like [`ModuleControllers`], registration here is **unchecked** — the
/// dependency check already happened module-locally at `register_module`
/// (against [`ModuleScope`]), so requiring the deps to be in the application
/// state would wrongly reject an endpoint injecting a private module bean.
///
/// `W` is an inference-only witness, like [`ModuleControllers`]' own: a
/// transport whose endpoints are generic over the state (a gRPC service's
/// `GrpcService<T, W>`, whose request-scope extractors resolve against `T`)
/// threads its per-endpoint witnesses through it. `()` for endpoint sets that
/// need none.
pub trait ModuleEndpoints<T: Clone + Send + Sync + 'static, W = ()> {
    /// Register every endpoint in the set, in declaration order.
    ///
    /// `module` is the declaring module's type name, carried only so a
    /// boot-time failure (missing transport plugin, duplicate endpoint) can
    /// name the slice that owns the endpoint instead of the endpoint alone.
    ///
    /// Fallible for the same reason [`ModuleControllers::register_all`] is:
    /// `try_build_state()` must not panic on a declared config key, and a
    /// missing transport plugin is a boot error rather than a panic.
    fn register_all(
        builder: AppBuilder<T>,
        module: &'static str,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError>;
}

impl<T: Clone + Send + Sync + 'static> ModuleEndpoints<T> for () {
    fn register_all(
        builder: AppBuilder<T>,
        _module: &'static str,
    ) -> Result<AppBuilder<T>, crate::beans::BeanError> {
        Ok(builder)
    }
}

