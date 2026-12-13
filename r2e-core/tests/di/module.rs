//! Feature modules (`FeatureModule` + `register_module`): closed subgraphs
//! with compile-time encapsulation.
//!
//! Covers: provider registration through `BeanList`, exports-only visibility
//! (private beans absent from the state but constructible from the context),
//! deferred controller registration at `build_state()` (including a
//! controller injecting a **private** module bean), module-to-module wiring
//! via imports/exports, empty controller tuples, and mixing modules with
//! app-level controllers.

use http_body_util::BodyExt;
use r2e_core::beans::BeanRegistry;
use r2e_core::di::module::{BeanList, FeatureModule};
use r2e_core::prelude::*;
use r2e_core::type_list::{TCons, TNil};
use tower::ServiceExt;

// ── Domain: one imported bean, one private bean, one exported bean ─────────

/// Imported from the app (satisfied via `.provide`).
#[derive(Clone)]
struct DbPool(&'static str);

/// Module-private bean — registered, but NOT exported (absent from `P`).
#[derive(Clone)]
struct UserRepo {
    pool: DbPool,
}

#[bean]
impl UserRepo {
    fn new(pool: DbPool) -> Self {
        Self { pool }
    }
}

/// Module-exported bean.
#[derive(Clone)]
struct UserService {
    repo: UserRepo,
}

#[bean]
impl UserService {
    fn new(repo: UserRepo) -> Self {
        Self { repo }
    }
}

/// Depends on the exported bean; the request-scoped field forces the fold to
/// infer a non-trivial extraction-marker witness.
#[controller(path = "/users")]
struct UserModuleController {
    #[inject]
    service: UserService,
    #[inject(request)]
    method: Method,
}

#[routes]
impl UserModuleController {
    #[get("/")]
    async fn list(&self) -> String {
        format!("{} via {}", self.service.repo.pool.0, self.method)
    }
}

/// Depends on the **private** bean — constructs from the retained context
/// even though `UserRepo` is not in the application state.
#[controller(path = "/admin")]
struct AdminController {
    #[inject]
    repo: UserRepo,
}

#[routes]
impl AdminController {
    #[get("/")]
    async fn peek(&self) -> String {
        format!("admin:{}", self.repo.pool.0)
    }
}

struct UserModule;

impl FeatureModule for UserModule {
    type Providers = TCons<UserRepo, TCons<UserService, TNil>>;
    type Controllers = (UserModuleController, AdminController);
    type Exports = TCons<UserService, TNil>;
    type Imports = TCons<DbPool, TNil>;
    type RequiredPlugins = ();
    type Plugins = ();
    type Endpoints = ();

    fn plugins() {}
}

// ── A second module importing the first module's export ────────────────────

#[derive(Clone)]
struct OrderService {
    users: UserService,
}

#[bean]
impl OrderService {
    fn new(users: UserService) -> Self {
        Self { users }
    }
}

#[controller(path = "/orders")]
struct OrderController {
    #[inject]
    orders: OrderService,
}

#[routes]
impl OrderController {
    #[get("/")]
    async fn list(&self) -> String {
        format!("orders for {}", self.orders.users.repo.pool.0)
    }
}

/// Declared via the `#[module]` macro (UserModule above keeps the
/// hand-written impl so both forms stay covered).
#[module(
    providers(OrderService),
    controllers(OrderController),
    exports(OrderService),
    imports(UserService)
)]
struct OrderModule;

/// A providers-only module: no controllers (`Controllers = ()`).
#[module]
struct HeadlessModule;

// ── A module controller with a bean-backed request extractor ───────────────
//
// `Stamp` mirrors how `AuthenticatedUser` extracts: a `FromRequestPartsVia`
// impl whose `HasBean` bound resolves the backing bean from the application
// **state** (not the context), with the index witness parked in `ViaBean<I>`.
// The backing bean must therefore be in `P` — here it is a module **import**
// satisfied by the app's `.provide`.

#[derive(Clone)]
struct StampSource(&'static str);

struct Stamp(String);

impl<S, I> r2e_core::web::extract::FromRequestPartsVia<S, r2e_core::web::extract::ViaBean<I>>
    for Stamp
where
    S: r2e_core::type_list::HasBean<StampSource, I> + Send + Sync,
    I: Send + Sync,
{
    type Rejection = r2e_core::HttpError;

    async fn from_request_parts_via(
        _parts: &mut r2e_core::http::header::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Stamp(state.get_bean().0.to_string()))
    }
}

#[controller(path = "/stamped")]
struct StampedController {
    #[inject]
    service: UserService,
    #[inject(request)]
    stamp: Stamp,
}

#[routes]
impl StampedController {
    #[get("/")]
    async fn index(&self) -> String {
        format!("{}+{}", self.service.repo.pool.0, self.stamp.0)
    }
}

#[module(
    providers(),
    controllers(StampedController),
    exports(),
    imports(UserService, StampSource)
)]
struct StampModule;

// ── App-level controller consuming a module export ─────────────────────────

#[controller(path = "/app")]
struct AppController {
    #[inject]
    service: UserService,
}

#[routes]
impl AppController {
    #[get("/")]
    async fn index(&self) -> String {
        format!("app:{}", self.service.repo.pool.0)
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

trait SameTy<B> {}
impl<A> SameTy<A> for A {}
fn assert_same<A: SameTy<B>, B>() {}

async fn get(router: &r2e_core::http::Routes, path: &str) -> (r2e_core::http::StatusCode, String) {
    let req = r2e_core::http::Request::builder()
        .uri(path)
        .body(r2e_core::http::Body::empty())
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

// ── Tests ───────────────────────────────────────────────────────────────────

/// `BeanList` derives the provided-types list and the aggregate deps list at
/// the type level.
#[test]
fn bean_list_type_level_fold() {
    type Providers = <UserModule as FeatureModule>::Providers;
    assert_same::<<Providers as BeanList>::Provided, TCons<UserRepo, TCons<UserService, TNil>>>();
    assert_same::<<Providers as BeanList>::Deps, TCons<DbPool, TCons<UserRepo, TNil>>>();
}

/// `BeanList::register_into` registers every provider so the graph resolves
/// them (given the import).
#[r2e_core::test]
async fn bean_list_registers_all_providers() {
    let mut registry = BeanRegistry::new();
    registry.provide(DbPool("mod-db"));
    <<UserModule as FeatureModule>::Providers as BeanList>::register_into(&mut registry);
    let ctx = registry.resolve().await.expect("graph must resolve");
    assert_eq!(ctx.get::<UserService>().repo.pool.0, "mod-db");
    assert_eq!(ctx.get::<UserRepo>().pool.0, "mod-db");
}

/// One `register_module` call registers providers AND controllers; private
/// beans stay out of the state but module controllers still construct.
#[r2e_core::test]
async fn register_module_end_to_end() {
    let app = r2e_core::AppBuilder::new()
        .provide(DbPool("mod-db"))
        .register_module::<UserModule>()
        .build_state()
        .await;

    // Encapsulation at runtime: the private bean is not in the state...
    assert!(app.state().bean::<UserRepo>().is_none());
    assert!(app.state().bean::<UserService>().is_some());
    // ...but remains constructible from the retained context.
    assert_eq!(app.bean_context().get::<UserRepo>().pool.0, "mod-db");

    let router = app.build();
    for (path, expected) in [("/users", "mod-db via GET"), ("/admin", "admin:mod-db")] {
        let (status, body) = get(&router, path).await;
        assert_eq!(status, r2e_core::http::StatusCode::OK, "route {path}");
        assert_eq!(body, expected, "route {path}");
    }
}

/// A module can import another module's export; app-level controllers can
/// consume exports; a controllers-less module is fine.
#[r2e_core::test]
async fn modules_compose_with_each_other_and_app_controllers() {
    let app = r2e_core::AppBuilder::new()
        .provide(DbPool("mod-db"))
        .register_module::<UserModule>()
        .register_module::<OrderModule>()
        .register_module::<HeadlessModule>()
        .build_state()
        .await
        .register_controller::<AppController>();

    let router = app.build();
    for (path, expected) in [
        ("/users", "mod-db via GET"),
        ("/admin", "admin:mod-db"),
        ("/orders", "orders for mod-db"),
        ("/app", "app:mod-db"),
    ] {
        let (status, body) = get(&router, path).await;
        assert_eq!(status, r2e_core::http::StatusCode::OK, "route {path}");
        assert_eq!(body, expected, "route {path}");
    }
}

/// Registration order between modules does not matter: `OrderModule` imports
/// `UserModule`'s export but is registered first. `P` accumulates all
/// exports before requirements are checked at `build_state()`, and the
/// runtime graph is one order-free topological sort.
#[r2e_core::test]
async fn module_registration_order_is_irrelevant() {
    let app = r2e_core::AppBuilder::new()
        .register_module::<OrderModule>()
        .register_module::<UserModule>()
        .provide(DbPool("mod-db"))
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/orders").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "orders for mod-db");
}

/// A module controller can use a bean-backed request extractor when the
/// backing bean is an import (imports join `P`, so the `HasBean` bound
/// against the state holds).
#[r2e_core::test]
async fn module_controller_with_bean_backed_extractor() {
    let app = r2e_core::AppBuilder::new()
        .provide(DbPool("mod-db"))
        .provide(StampSource("stamp-1"))
        .register_module::<UserModule>()
        .register_module::<StampModule>()
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/stamped").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "mod-db+stamp-1");
}

// ── Module-declared required plugins (Phase 6) ──────────────────────────────

/// A bean provided by a plugin (not by any module).
#[derive(Clone, Debug, PartialEq)]
struct PluginBean(u32);

/// Minimal plugin providing `PluginBean`.
struct MarkerPlugin;

impl r2e_core::Plugin for MarkerPlugin {
    type Provided = (PluginBean,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        _ctx: &mut r2e_core::plugin::PluginBuildContext,
    ) -> Result<(PluginBean,), r2e_core::plugin::PluginBuildError> {
        Ok((PluginBean(7),))
    }
}

/// A module declaring `MarkerPlugin` as a required plugin.
struct NeedsPluginModule;

impl FeatureModule for NeedsPluginModule {
    type Providers = TNil;
    type Controllers = ();
    type Exports = TNil;
    type Imports = TNil;
    type RequiredPlugins = (MarkerPlugin,);
    type Plugins = ();
    type Endpoints = ();

    fn plugins() {}
}

// ── module(...) import form: compose on another module's exports ────────────

#[derive(Clone)]
struct InvoiceService {
    users: UserService,
}

#[bean]
impl InvoiceService {
    fn new(users: UserService) -> Self {
        Self { users }
    }
}

#[controller(path = "/invoices")]
struct InvoiceController {
    #[inject]
    invoices: InvoiceService,
}

#[routes]
impl InvoiceController {
    #[get("/")]
    async fn list(&self) -> String {
        format!("invoices for {}", self.invoices.users.repo.pool.0)
    }
}

/// Imports another module by name: `module(UserModule)` appends
/// `UserModule::Exports` (`UserService`) to this module's `Imports` — no need
/// to restate the exported bean type.
#[module(
    providers(InvoiceService),
    controllers(InvoiceController),
    exports(InvoiceService),
    imports(module(UserModule))
)]
struct InvoiceModule;

#[derive(Clone)]
struct ReportService {
    users: UserService,
    pool: DbPool,
}

#[bean]
impl ReportService {
    fn new(users: UserService, pool: DbPool) -> Self {
        Self { users, pool }
    }
}

#[controller(path = "/reports")]
struct ReportController {
    #[inject]
    reports: ReportService,
}

#[routes]
impl ReportController {
    #[get("/")]
    async fn list(&self) -> String {
        format!(
            "reports for {}/{}",
            self.reports.pool.0, self.reports.users.repo.pool.0
        )
    }
}

/// Mixes a plain bean import (`DbPool`) with a module import
/// (`module(UserModule)` → `UserService`).
#[module(
    providers(ReportService),
    controllers(ReportController),
    exports(ReportService),
    imports(DbPool, module(UserModule))
)]
struct ReportModule;

/// The `module(...)` import form appends the imported module's exports to
/// `Imports` at the type level; mixing bean + module imports keeps the plain
/// beans at the head and the exports appended after.
#[test]
fn module_import_appends_exports() {
    assert_same::<<InvoiceModule as FeatureModule>::Imports, TCons<UserService, TNil>>();
    assert_same::<<ReportModule as FeatureModule>::Imports, TCons<DbPool, TCons<UserService, TNil>>>(
    );
}

/// A module can import another module by name (`imports(module(UserModule))`):
/// the imported module's exports join this module's scope. The imported module
/// is NOT auto-registered — the app registers both.
#[r2e_core::test]
async fn module_imports_module_by_name() {
    let app = AppBuilder::new()
        .provide(DbPool("mod-db"))
        .register_module::<UserModule>()
        .register_module::<InvoiceModule>()
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/invoices").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "invoices for mod-db");
}

/// `imports(...)` mixes plain bean types and `module(...)` freely.
#[r2e_core::test]
async fn module_imports_mixed_bean_and_module() {
    let app = AppBuilder::new()
        .provide(DbPool("mod-db"))
        .register_module::<UserModule>()
        .register_module::<ReportModule>()
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/reports").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "reports for mod-db/mod-db");
}

#[r2e_core::test]
async fn module_required_plugin_present_compiles_and_builds() {
    use r2e_core::type_list::BeanAccess;
    // `MarkerPlugin` is installed before the module, so its provided bean is in
    // `P` and the required-plugin check passes at `register_module`.
    let app = AppBuilder::new()
        .plugin(MarkerPlugin)
        .register_module::<NeedsPluginModule>()
        .build_state()
        .await;

    assert_eq!(app.state().get::<PluginBean>(), PluginBean(7));
}

// ── Modules bringing their own plugins (Plan 2) ─────────────────────────────

/// Provided by a plugin a *module* brings — app-global like any plugin bean.
#[derive(Clone, Debug, PartialEq)]
struct BroughtBean(u32);

/// Plugin installed by a module's `plugins(..)` declaration rather than by the
/// app's `.plugin(..)`.
struct BroughtPlugin(u32);

impl r2e_core::Plugin for BroughtPlugin {
    type Provided = (BroughtBean,);
    type Deps = ();
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        _deps: (),
        _config: Option<()>,
        _ctx: &mut r2e_core::plugin::PluginBuildContext,
    ) -> Result<(BroughtBean,), r2e_core::plugin::PluginBuildError> {
        Ok((BroughtBean(self.0),))
    }
}

/// A module-private provider depending on the brought plugin's bean: proves
/// the plugin's provisions are inside the module's local resolution scope.
#[derive(Clone)]
struct BroughtConsumer {
    bean: BroughtBean,
}

#[bean]
impl BroughtConsumer {
    fn new(bean: BroughtBean) -> Self {
        Self { bean }
    }
}

#[controller(path = "/brought")]
struct BroughtController {
    #[inject]
    consumer: BroughtConsumer,
    #[inject]
    bean: BroughtBean,
}

#[routes]
impl BroughtController {
    #[get("/")]
    async fn show(&self) -> String {
        format!("{}+{}", self.bean.0, self.consumer.bean.0)
    }
}

/// Brings `BroughtPlugin`: no `exports(..)` entry is needed (nor allowed) for
/// the plugin's bean — plugin provisions are app-global by construction.
#[module(
    providers(BroughtConsumer),
    controllers(BroughtController),
    plugins(BroughtPlugin = BroughtPlugin(11))
)]
struct BringsPluginModule;

/// An **app** controller reading the bean of a plugin a module brought.
#[controller(path = "/app-sees-brought")]
struct AppSeesBroughtController {
    #[inject]
    bean: BroughtBean,
}

#[routes]
impl AppSeesBroughtController {
    #[get("/")]
    async fn show(&self) -> String {
        format!("app:{}", self.bean.0)
    }
}

/// Only *needs* the plugin — brought by another module registered before it.
#[module(requires_plugins(BroughtPlugin))]
struct RequiresBroughtModule;

/// Brings the same plugin the app installs — the double-install error case.
#[module(plugins(BroughtPlugin = BroughtPlugin(22)))]
struct AlsoBringsPluginModule;

/// A module brings a plugin: it is installed at `register_module`, its bean is
/// in the module's local scope (a private provider depends on it), and the
/// module's own controller can inject it.
#[r2e_core::test]
async fn module_brings_plugin_and_controller_uses_its_bean() {
    let app = AppBuilder::new()
        .register_module::<BringsPluginModule>()
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/brought").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "11+11");
}

/// A brought plugin's provisions join the **app-global** provision list, so an
/// app-level controller (and the state itself) sees the bean without the module
/// exporting anything.
#[r2e_core::test]
async fn module_brought_plugin_bean_is_visible_to_app_controllers() {
    use r2e_core::type_list::BeanAccess;

    let app = AppBuilder::new()
        .register_module::<BringsPluginModule>()
        .build_state()
        .await
        .register_controller::<AppSeesBroughtController>();

    assert_eq!(app.state().get::<BroughtBean>(), BroughtBean(11));

    let router = app.build();
    let (status, body) = get(&router, "/app-sees-brought").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "app:11");
}

/// `requires_plugins(..)` is satisfied by a plugin **another module** brought,
/// as long as that module is registered first — the check runs against the
/// post-install provision list.
#[r2e_core::test]
async fn module_required_plugin_satisfied_by_earlier_module() {
    use r2e_core::type_list::BeanAccess;

    let app = AppBuilder::new()
        .register_module::<BringsPluginModule>()
        .register_module::<RequiresBroughtModule>()
        .build_state()
        .await;

    assert_eq!(app.state().get::<BroughtBean>(), BroughtBean(11));
}

/// A plugin has exactly one owner: installing it from the app *and* from a
/// module is a boot error naming both owners and pointing at
/// `requires_plugins`.
#[r2e_core::test]
async fn plugin_installed_by_app_and_module_names_both_owners() {
    use r2e_core::beans::BeanError;

    let err = AppBuilder::new()
        .plugin(BroughtPlugin(11))
        .register_module::<AlsoBringsPluginModule>()
        .try_build_state()
        .await
        .err()
        .expect("double plugin install must fail");

    match &err {
        BeanError::DuplicatePlugin { plugin, owners } => {
            assert_eq!(*plugin, "BroughtPlugin");
            assert_eq!(
                owners,
                &vec![
                    "app".to_string(),
                    "module 'AlsoBringsPluginModule'".to_string()
                ]
            );
        }
        other => panic!("expected DuplicatePlugin, got {other:?}"),
    }

    let rendered = err.to_string();
    assert!(
        rendered.contains("by app and by module 'AlsoBringsPluginModule'"),
        "{rendered}"
    );
    assert!(
        rendered.contains("requires_plugins(BroughtPlugin)"),
        "{rendered}"
    );
}

// ── A module controller whose declared config is missing ───────────────────
//
// Module and plugin controllers are registered *inside* `try_build_state()`,
// after the graph resolves. A controller that declares a config key the loaded
// config does not have used to panic there — even on the `try_` path. It is a
// boot error now, carrying the same aggregated report an app-level controller
// produces plus the controller that declared the keys.

#[controller(path = "/billing")]
struct BillingController {
    #[config("billing.api-key")]
    api_key: String,
}

#[routes]
impl BillingController {
    #[get("/")]
    async fn ping(&self) -> String {
        self.api_key.clone()
    }
}

#[module(controllers(BillingController), imports(R2eConfig))]
struct BillingModule;

#[r2e_core::test]
async fn a_module_controller_with_missing_config_fails_the_build() {
    let err = AppBuilder::new()
        .register_module::<BillingModule>()
        .override_config(r2e_core::config::R2eConfig::empty())
        .load_config::<()>()
        .try_build_state()
        .await
        .map(|_| ())
        .expect_err("the controller declares a key the config does not have");

    let rendered = err.to_string();
    // The controller that declared the keys is named…
    assert!(
        rendered.contains("BillingController"),
        "the error must name the controller: {rendered}"
    );
    // …and the aggregated report is preserved verbatim inside it.
    assert!(
        rendered.contains("CONFIGURATION ERRORS"),
        "the aggregated report must survive: {rendered}"
    );
    assert!(
        rendered.contains("billing.api-key"),
        "the missing key must be listed: {rendered}"
    );
}

// ── Module endpoints: the transport-agnostic hook (ticket #989) ────────────
//
// `FeatureModule::Endpoints` is what lets a vertical slice own a non-HTTP
// endpoint (a gRPC service, via `r2e_grpc::ModuleGrpcServices`) exactly like
// its controllers. r2e-core knows only the two halves of the contract, so this
// exercises them with a hand-written endpoint set — no transport crate needed:
//
// - the declared `Deps` are checked against the module scope at
//   `register_module` (a private provider is IN scope — that is the point);
// - `register_all` runs at `build_state()`, after the module's controllers,
//   against the retained bean context where private beans exist.

/// App-level bean the endpoint writes its trace into (imported by the module).
#[derive(Clone, Default)]
struct EndpointLedger(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// Module-**private** provider — absent from the application state, but
/// injectable by the module's endpoint.
#[derive(Clone)]
struct PrivateGreeting(&'static str);

#[bean]
impl PrivateGreeting {
    fn new() -> Self {
        Self("bonjour")
    }
}

/// Stands in for `r2e_grpc::ModuleGrpcServices<(GreeterService,)>`.
struct TestEndpoints;

impl r2e_core::di::module::ModuleEndpointSet for TestEndpoints {
    // A private provider AND an import — both must be in the module scope.
    type Deps = TCons<PrivateGreeting, TCons<EndpointLedger, TNil>>;
}

impl<T: Clone + Send + Sync + 'static> r2e_core::di::module::ModuleEndpoints<T> for TestEndpoints {
    fn register_all(
        builder: AppBuilder<T>,
        module: &'static str,
    ) -> Result<AppBuilder<T>, r2e_core::beans::BeanError> {
        let ctx = builder.bean_context();
        // Resolved from the retained context — `PrivateGreeting` is NOT in the
        // application state.
        let greeting = ctx.get::<PrivateGreeting>();
        let ledger = ctx.get::<EndpointLedger>();
        // `module` is the owning module's type name, passed by the core so a
        // failing endpoint can name its module in the boot error.
        ledger
            .0
            .lock()
            .unwrap()
            .push(format!("endpoint:{}:{module}", greeting.0));
        Ok(builder)
    }
}

/// A controller in the same slice — endpoints and controllers coexist.
#[controller(path = "/slice")]
struct SliceController {
    #[inject]
    ledger: EndpointLedger,
}

#[routes]
impl SliceController {
    #[get("/")]
    async fn index(&self) -> String {
        format!("slice:{}", self.ledger.0.lock().unwrap().len())
    }
}

struct EndpointModule;

impl FeatureModule for EndpointModule {
    type Providers = TCons<PrivateGreeting, TNil>;
    type Controllers = (SliceController,);
    type Exports = TNil;
    type Imports = TCons<EndpointLedger, TNil>;
    type RequiredPlugins = ();
    type Plugins = ();
    type Endpoints = TestEndpoints;

    fn plugins() {}
}

#[r2e_core::test]
async fn a_module_endpoint_registers_from_the_retained_context() {
    let ledger = EndpointLedger::default();

    let state = AppBuilder::new()
        .provide(ledger.clone())
        .register_module::<EndpointModule>()
        .build_state()
        .await;

    let entries = ledger.0.lock().unwrap().clone();
    assert_eq!(
        entries.len(),
        1,
        "the module's endpoint set must be registered exactly once: {entries:?}"
    );
    assert!(
        entries[0].starts_with("endpoint:bonjour:") && entries[0].ends_with("EndpointModule"),
        "the module's endpoint set must be registered exactly once by `build_state()`, \
         resolving the module's private provider from the retained bean context, and \
         receives its owning module's name: {entries:?}"
    );

    // The private provider stayed private: it is not in the application state.
    assert!(
        state.state().bean::<PrivateGreeting>().is_none(),
        "`PrivateGreeting` is not exported and must be absent from the state"
    );
}

// ── Module endpoints: failures reach the boot-error channel ────────────────
//
// A transport crate maps its registration failures onto `BeanError` so
// `try_build_state()` stays non-panicking (r2e-grpc maps a missing
// `GrpcServer` plugin, a config-validation failure, and a duplicate service
// name). Core-side, the contract is just: whatever `register_all` returns is
// the error `try_build_state()` yields — and `build_state()` panics with the
// rendered message rather than dressing it up as a resolution failure.

/// Stands in for a module gRPC service registered without the `GrpcServer`
/// plugin — the transport crate's `register_all` returns the boot error.
struct FailingEndpoints;

impl r2e_core::di::module::ModuleEndpointSet for FailingEndpoints {
    type Deps = TNil;
}

impl<T: Clone + Send + Sync + 'static> r2e_core::di::module::ModuleEndpoints<T>
    for FailingEndpoints
{
    fn register_all(
        _builder: AppBuilder<T>,
        module: &'static str,
    ) -> Result<AppBuilder<T>, r2e_core::beans::BeanError> {
        Err(r2e_core::beans::BeanError::MissingTransportPlugin {
            endpoint: "demo::GreeterService",
            module,
            plugin: "GrpcServer",
        })
    }
}

struct FailingEndpointModule;

impl FeatureModule for FailingEndpointModule {
    type Providers = TNil;
    type Controllers = ();
    type Exports = TNil;
    type Imports = TNil;
    type RequiredPlugins = ();
    type Plugins = ();
    type Endpoints = FailingEndpoints;

    fn plugins() {}
}

#[r2e_core::test]
async fn a_failing_module_endpoint_surfaces_on_the_boot_error_channel() {
    let err = AppBuilder::new()
        .register_module::<FailingEndpointModule>()
        .try_build_state()
        .await
        .err()
        .expect("a failing endpoint registration must fail the build");

    let rendered = err.to_string();
    assert!(
        matches!(
            err,
            r2e_core::beans::BeanError::MissingTransportPlugin { .. }
        ),
        "the transport's error must reach `try_build_state` unchanged: {rendered}"
    );
    assert!(
        rendered.contains("demo::GreeterService"),
        "the message must name the endpoint: {rendered}"
    );
    assert!(
        rendered.contains("GrpcServer"),
        "the message must name the missing plugin: {rendered}"
    );
    assert!(
        rendered.contains("FailingEndpointModule"),
        "the message must name the module that declared the endpoint: {rendered}"
    );
}

#[r2e_core::test]
async fn a_duplicate_module_endpoint_message_names_the_clashing_name() {
    let rendered = r2e_core::beans::BeanError::DuplicateEndpoint {
        endpoint: "demo::GreeterService",
        module: "demo::GreeterModule",
        name: "greeter.Greeter",
    }
    .to_string();

    assert!(
        rendered.contains("demo::GreeterService")
            && rendered.contains("demo::GreeterModule")
            && rendered.contains("greeter.Greeter"),
        "a duplicate endpoint must name the endpoint, its module and the clashing \
         transport-level name: {rendered}"
    );
}

// ── Module aggregates: `#[module(modules(..))]` + `register_modules` ────────
//
// An aggregate names the app's module blueprint once so the app and its tests
// share a single registration line. It composes only modules — it owns no
// providers, controllers or scope of its own — and `register_modules` folds
// `register_module` over the members in the listed order.

/// The app blueprint: two modules, one importing the other's export.
#[module(modules(UserModule, OrderModule))]
struct AppModules;

/// An aggregate that also brings a module owning a plugin, to check the
/// brought plugin is installed through the fold like a direct registration.
#[module(modules(BringsPluginModule, RequiresBroughtModule))]
struct PluginModules;

/// One `register_modules::<AppModules>()` registers every member: providers,
/// controllers and cross-module wiring behave exactly as the hand-written
/// `register_module` chain.
#[r2e_core::test]
async fn register_modules_registers_every_member() {
    let app = AppBuilder::new()
        .provide(DbPool("agg-db"))
        .register_modules::<AppModules>()
        .build_state()
        .await;

    // `UserModule`'s private bean stays private; its export is app-global.
    assert!(app.state().bean::<UserRepo>().is_none());
    assert!(app.state().bean::<UserService>().is_some());

    let router = app.build();
    for (path, expected) in [
        ("/users", "agg-db via GET"),
        ("/admin", "admin:agg-db"),
        // Cross-module wiring: OrderModule imports UserModule's export.
        ("/orders", "orders for agg-db"),
    ] {
        let (status, body) = get(&router, path).await;
        assert_eq!(status, r2e_core::http::StatusCode::OK, "route {path}");
        assert_eq!(body, expected, "route {path}");
    }
}

/// An aggregate composes with the rest of the builder: app-level controllers,
/// extra `register_module` calls, and plugins a member brings.
#[r2e_core::test]
async fn register_modules_composes_with_the_rest_of_the_builder() {
    use r2e_core::type_list::BeanAccess;

    let app = AppBuilder::new()
        .register_modules::<PluginModules>()
        .build_state()
        .await
        .register_controller::<AppSeesBroughtController>();

    // The plugin brought by a member is installed by the fold, and its bean is
    // app-global.
    assert_eq!(app.state().get::<BroughtBean>(), BroughtBean(11));

    let router = app.build();
    for (path, expected) in [("/brought", "11+11"), ("/app-sees-brought", "app:11")] {
        let (status, body) = get(&router, path).await;
        assert_eq!(status, r2e_core::http::StatusCode::OK, "route {path}");
        assert_eq!(body, expected, "route {path}");
    }
}

/// Tuple sugar: `register_modules::<(A, B)>()` needs no named aggregate.
#[r2e_core::test]
async fn register_modules_accepts_a_tuple_of_modules() {
    let app = AppBuilder::new()
        .provide(DbPool("tuple-db"))
        .register_modules::<(UserModule, OrderModule)>()
        .build_state()
        .await;

    let router = app.build();
    let (status, body) = get(&router, "/orders").await;
    assert_eq!(status, r2e_core::http::StatusCode::OK);
    assert_eq!(body, "orders for tuple-db");
}

// ── Diagnostics name the module that owns the bean (#1492) ─────────────────
//
// The bean graph is `TypeId`-keyed for the whole app, so a module's private
// provider still occupies the one slot of its type. The registry records which
// module registered each provider; a duplicate and a failing constructor both
// name it.

/// Private to both modules below: neither exports it.
#[derive(Clone)]
struct PrivateClock;

#[bean]
impl PrivateClock {
    fn new() -> Self {
        Self
    }
}

#[module(providers(PrivateClock))]
struct MetricsModule;

#[module(providers(PrivateClock))]
struct AuditModule;

/// R3: two modules each keep a private bean of the same type. The message
/// names both modules and proposes the remedies that apply (one provider, or
/// newtypes) — not the override recipe, which is wrong here.
#[r2e_core::test]
async fn a_private_bean_duplicated_across_modules_names_both_modules() {
    use r2e_core::beans::BeanError;

    let err = AppBuilder::new()
        .register_module::<MetricsModule>()
        .register_module::<AuditModule>()
        .try_build_state()
        .await
        .err()
        .expect("two providers of one type must fail");

    match &err {
        BeanError::DuplicateBean { type_name, owners } => {
            assert_eq!(type_name, std::any::type_name::<PrivateClock>());
            assert_eq!(
                owners,
                &["module 'MetricsModule'", "module 'AuditModule'"]
            );
        }
        other => panic!("expected DuplicateBean, got {other:?}"),
    }
    let rendered = err.to_string();
    assert!(
        rendered.starts_with(&format!(
            "Bean of type '{}' is registered more than once: \
             by module 'MetricsModule' and by module 'AuditModule'.",
            std::any::type_name::<PrivateClock>()
        )),
        "{rendered}"
    );
    assert!(rendered.contains("newtype"), "{rendered}");
    assert!(
        !rendered.contains("override_bean") && !rendered.contains("with_default_bean"),
        "the override remedy does not apply to a cross-module collision: {rendered}"
    );
}

/// The app-level half of a collision is named too, in registration order.
#[r2e_core::test]
async fn a_module_bean_colliding_with_an_app_bean_names_the_app_and_the_module() {
    let err = AppBuilder::new()
        .register::<PrivateClock>()
        .register_module::<MetricsModule>()
        .try_build_state()
        .await
        .err()
        .expect("two providers of one type must fail");

    match &err {
        r2e_core::beans::BeanError::DuplicateBean { owners, .. } => {
            assert_eq!(owners, &["app", "module 'MetricsModule'"]);
        }
        other => panic!("expected DuplicateBean, got {other:?}"),
    }
    let rendered = err.to_string();
    assert!(
        rendered.contains("registered more than once: by app and by module 'MetricsModule'."),
        "{rendered}"
    );
}

/// No module involved: every owner is `app` and the message keeps the
/// override recipe.
#[r2e_core::test]
async fn an_app_level_duplicate_keeps_the_bare_type_name() {
    use r2e_core::beans::BeanError;

    let mut registry = BeanRegistry::new();
    registry.register::<PrivateClock>();
    registry.register::<PrivateClock>();
    let err = registry.resolve().await.err().expect("duplicate");

    match &err {
        BeanError::DuplicateBean { type_name, owners } => {
            assert_eq!(type_name, std::any::type_name::<PrivateClock>());
            assert_eq!(owners, &["app", "app"]);
        }
        other => panic!("expected DuplicateBean, got {other:?}"),
    }
    assert!(err.to_string().contains(".override_bean()"), "{err}");
}

// ── The private-bean pattern: `pub struct` in a private `mod` (#1492 R7) ───
//
// `#[bean]` / `#[module]` name their dependencies and providers in associated
// types (`Bean::Deps`, `FeatureModule::Providers`), and rustc refuses a type
// that is less visible than the item whose interface names it (E0446). A bean
// that must stay private to its module is therefore declared `pub` inside a
// module that is not itself reachable.

mod hidden {
    use r2e_core::prelude::*;

    /// `pub`, but unnameable outside this file: the parent `mod` is private.
    #[derive(Clone)]
    pub struct SealedRepo;

    #[bean]
    impl SealedRepo {
        fn new() -> Self {
            Self
        }
    }
}

#[derive(Clone)]
pub struct SealedService {
    _repo: hidden::SealedRepo,
}

#[bean]
impl SealedService {
    fn new(repo: hidden::SealedRepo) -> Self {
        Self { _repo: repo }
    }
}

#[module(providers(hidden::SealedRepo, SealedService), exports(SealedService))]
pub struct SealedModule;

/// A `pub` module and a `pub` exported bean over a bean that is `pub` only
/// inside a private `mod`: compiles (that is the point) and the private bean
/// stays out of the application state.
#[r2e_core::test]
async fn a_pub_module_keeps_a_bean_private_through_a_private_mod() {
    use r2e_core::type_list::BeanAccess;

    let app = AppBuilder::new()
        .register_module::<SealedModule>()
        .build_state()
        .await;
    let _exported: SealedService = app.state().get::<SealedService>();
}

#[derive(Debug)]
struct LedgerUnavailable;

impl std::fmt::Display for LedgerUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ledger file is locked")
    }
}

impl std::error::Error for LedgerUnavailable {}

#[derive(Clone)]
struct Ledger;

#[producer]
async fn open_ledger() -> Result<Ledger, LedgerUnavailable> {
    Err(LedgerUnavailable)
}

#[module(providers(OpenLedger))]
struct LedgerModule;

/// R4: a failing producer registered by a module carries the module in its
/// own field (`bean` stays the bare type name), and the original error stays
/// the direct `source()`.
#[r2e_core::test]
async fn a_failing_module_producer_names_the_module() {
    let err = AppBuilder::new()
        .register_module::<LedgerModule>()
        .try_build_state()
        .await
        .err()
        .expect("the ledger refuses to open");

    match &err {
        r2e_core::beans::BeanError::BeanBuild { bean, module, .. } => {
            assert_eq!(*bean, std::any::type_name::<Ledger>());
            assert_eq!(*module, Some("LedgerModule"));
        }
        other => panic!("expected BeanBuild, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        format!(
            "Bean '{}' (provided by module 'LedgerModule') failed to build: \
             ledger file is locked",
            std::any::type_name::<Ledger>()
        )
    );
    let source = std::error::Error::source(&err).expect("source preserved");
    assert!(source.downcast_ref::<LedgerUnavailable>().is_some());
}

/// The same producer registered by the app keeps the message it always had.
#[r2e_core::test]
async fn a_failing_app_producer_names_no_module() {
    let err = AppBuilder::new()
        .register::<OpenLedger>()
        .try_build_state()
        .await
        .err()
        .expect("the ledger refuses to open");

    assert!(matches!(
        err,
        r2e_core::beans::BeanError::BeanBuild { module: None, .. }
    ));
    assert_eq!(
        err.to_string(),
        format!(
            "Bean '{}' failed to build: ledger file is locked",
            std::any::type_name::<Ledger>()
        )
    );
}

#[r2e_core::test]
async fn forward_module_imports_share_the_pinned_private_provider() {
    use r2e_core::type_list::BeanAccess;
    let app = r2e_core::AppBuilder::new()
        .override_bean(UserRepo {
            pool: DbPool("pinned"),
        })
        .register_modules::<(OrderModule, UserModule)>()
        .provide(DbPool("production"))
        .try_build_state()
        .await
        .unwrap();
    assert_eq!(app.state().get::<DbPool>().0, "production");
    assert!(app.state().bean::<UserRepo>().is_none());
    assert_eq!(
        app.bean_context().as_ref().get::<UserRepo>().pool.0,
        "pinned"
    );
    assert_eq!(
        app.state().get::<OrderService>().users.repo.pool.0,
        "pinned"
    );
    let router = app.build();
    for (path, expected) in [("/admin", "admin:pinned"), ("/orders", "orders for pinned")] {
        let (status, body) = get(&router, path).await;
        assert_eq!(status, r2e_core::http::StatusCode::OK);
        assert_eq!(body, expected);
    }
}
