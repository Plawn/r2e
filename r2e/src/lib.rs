//! R2E — a Quarkus-like ergonomic layer over Axum.
//!
//! This facade crate re-exports all R2E sub-crates through a single
//! dependency with feature flags. Import everything you need with:
//!
//! ```ignore
//! use r2e::prelude::*;
//! ```
//!
//! # Feature flags
//!
//! | Feature       | Default | Crate                     |
//! |---------------|---------|---------------------------|
//! | `yaml`        | **yes** | `r2e-core/yaml` (`application.yaml` / `from_yaml_str`) |
//! | `validation`  | **yes** | `r2e-core/validation` (`garde` request/config validation) |
//! | `events`      | **yes** | `r2e-events`              |
//! | `utils`       | **yes** | `r2e-utils`               |
//! | `security`    | no      | `r2e-security` (JWT/JWKS) |
//! | `data-sqlx`   | no      | `r2e-data-sqlx`           |
//! | `data-diesel` | no      | `r2e-data-diesel`         |
//! | `sqlx-sqlite` / `sqlx-postgres` / `sqlx-mysql` | no | managed SQLx transactions |
//! | `diesel-sqlite` / `diesel-postgres` / `diesel-mysql` | no | managed Diesel transactions |
//! | `scheduler`   | no      | `r2e-scheduler`           |
//! | `executor`    | no      | `r2e-executor` (managed task pool, à la J2EE `ManagedExecutorService`) |
//! | `cache`       | no      | `r2e-cache`               |
//! | `rate-limit`  | no      | `r2e-rate-limit`          |
//! | `openapi`     | no      | `r2e-openapi` (also add `schemars = "1"` to your deps) |
//! | `prometheus`  | no      | `r2e-prometheus`          |
//! | `openfga`     | no      | `r2e-openfga`             |
//! | `metrics-facade` | no   | `r2e-prometheus/metrics-facade` — HTTP metrics through the `metrics` facade into the app's own recorder (**not** in `full`) |
//! | `events-iggy`     | no  | `r2e-events-iggy` (Apache Iggy backend) |
//! | `events-kafka`    | no  | `r2e-events-kafka` (Apache Kafka backend) |
//! | `events-pulsar`   | no  | `r2e-events-pulsar` (Apache Pulsar backend) |
//! | `events-rabbitmq` | no  | `r2e-events-rabbitmq` (RabbitMQ/AMQP backend) |
//! | `static`      | no      | `r2e-static` (embedded static file serving + SPA fallback) |
//! | `tenant`      | no      | `r2e-tenant` (multi-tenant bean routing: `Tenant<T>`, per-tenant resources) |
//! | `tenant-sqlx` | no      | per-tenant SQLx pools/transactions (`TenantPools`, `TenantTx`, `PoolSource`) |
//! | `tenant-diesel` | no    | per-tenant Diesel r2d2 pools/transactions (`TenantPools`, `TenantTx`, `PoolSource`) |
//! | `dev-reload`  | no      | `r2e-devtools` (Subsecond hot-patch, **not** in `full`) |
//! | `full`        | no      | Bundled framework modules; database/event backends, QUIC, and dev reload stay opt-in |
#![doc(
    html_logo_url = "https://raw.githubusercontent.com/Plawn/r2e/master/assets/logo.png",
    html_favicon_url = "https://raw.githubusercontent.com/Plawn/r2e/master/docs/book/theme/favicon.png"
)]

// Re-export sub-crates as public modules so they're accessible as
// `r2e::r2e_core`, `r2e::r2e_events`, etc.
//
// The proc macros use `proc-macro-crate` to detect whether the user depends
// on `r2e` (facade) or individual crates, and generate the correct paths.
pub extern crate r2e_core;
pub extern crate r2e_macros;

#[cfg(feature = "rate-limit")]
pub extern crate r2e_rate_limit;

// Re-export everything from r2e-core at the top level for convenience.
pub use r2e_core::*;

#[cfg(feature = "security")]
pub use r2e_security;

#[cfg(feature = "secrets")]
pub use r2e_secrets;

/// External secret providers (`PollingSecretEngine`, `HttpJsonSecretProvider`,
/// `InfisicalSecretProvider`).
#[cfg(feature = "secrets")]
pub mod secrets {
    pub use r2e_secrets::*;
}

#[cfg(feature = "events")]
pub use r2e_events;

#[cfg(feature = "events-iggy")]
pub use r2e_events_iggy;

#[cfg(feature = "events-kafka")]
pub use r2e_events_kafka;

#[cfg(feature = "events-pulsar")]
pub use r2e_events_pulsar;

#[cfg(feature = "events-rabbitmq")]
pub use r2e_events_rabbitmq;

#[cfg(feature = "utils")]
pub use r2e_utils;

#[cfg(feature = "data-sqlx")]
pub use r2e_data_sqlx;

#[cfg(feature = "data-diesel")]
pub use r2e_data_diesel;

#[cfg(feature = "scheduler")]
pub use r2e_scheduler;

#[cfg(feature = "executor")]
pub use r2e_executor;

#[cfg(feature = "cache")]
pub use r2e_cache;

#[cfg(feature = "oidc")]
pub use r2e_oidc;

#[cfg(feature = "openapi")]
pub use r2e_openapi;

#[cfg(feature = "prometheus")]
pub use r2e_prometheus;

#[cfg(feature = "openfga")]
pub use r2e_openfga;

#[cfg(feature = "grpc")]
pub use r2e_grpc;

#[cfg(feature = "mcp")]
pub use r2e_mcp;

#[cfg(feature = "static")]
pub use r2e_static;

#[cfg(feature = "tenant")]
pub use r2e_tenant;

/// Multi-tenant bean routing: [`Tenant<T>`](r2e_tenant::Tenant) extractors,
/// resolvers, per-tenant resource maps, and the two plugins.
///
/// The readable alias for `r2e::r2e_tenant` — `use r2e::tenant::{PerTenant,
/// Tenancy, Tenant};`.
#[cfg(feature = "tenant")]
pub mod tenant {
    pub use r2e_tenant::*;
}

#[cfg(feature = "observability")]
pub use r2e_observability;

#[cfg(feature = "dev-reload")]
pub mod devtools {
    pub use r2e_core::runtime::dev::mark_hot_reload_loop;
    pub use r2e_devtools::*;
}

/// Declare the standard binary entry point for an [`App`](r2e_core::App).
///
/// The macro includes the package's canonical `src/app.rs` directly in the
/// binary tip crate, generates `main`, and delegates to [`launch!`]. The same
/// `app.rs` can therefore be included by `lib.rs` for integration tests without
/// making users maintain `cfg` or crate-name-dependent imports in `main.rs`.
///
/// ```ignore
/// r2e::app_main!(MyApp);
/// ```
///
/// This conventional form expects the application source at `src/app.rs`. Use
/// `#[r2e::main]` with [`launch!`] directly when a custom entry point is needed.
///
/// # Tracing
///
/// [`launch`](r2e_core::launch) captures the logs emitted before the
/// subscriber exists (`App::setup`, config loading, plugin setup), and
/// `build_state()` installs it from the application's own `tracing:` section
/// plus the layers contributed with `.tracing_layer(..)`, replaying what was
/// captured. `tracing.enabled: false` installs nothing (the app owns the
/// subscriber). There is no `tracing = …` argument any more — see
/// `docs/migration/tracing-single-path.md`.
#[macro_export]
macro_rules! app_main {
    ($app:ty) => {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/app.rs"));

        #[$crate::main]
        async fn main() {
            // A boot failure is an operational error, not a bug: print one
            // line (plus the `source()` chain) and exit non-zero, rather than
            // the panic + backtrace + exit code 101 that `unwrap` would give.
            $crate::exit_on_boot_error($crate::launch!($app).await);
        }
    };
    ($app:ty, tracing = $tracing:expr) => {
        ::core::compile_error!(
            "`tracing = …` was removed: the subscriber is installed by `build_state()` from the `tracing:` section (`tracing.enabled: false` to install nothing) — see docs/migration/tracing-single-path.md"
        );
    };
}

/// Launch an [`App`](r2e_core::App) from a custom `main`.
///
/// ```ignore
/// #[r2e::main]
/// async fn main() {
///     // Same contract as `app_main!`: one `error:` line and exit code 1.
///     r2e::exit_on_boot_error(r2e::launch!(MyApp).await);
/// }
/// ```
///
/// Expands to an `async` block that yields the same
/// `Result<(), BootError>` as [`launch`](r2e_core::launch), so it is awaited
/// exactly like the function form.
///
/// # Why this is a macro and not just `launch::<A>()`
///
/// Under the `dev-reload` feature this macro drives the Subsecond hot-patch
/// loop, and it must do so from a **concrete, named function defined in the tip
/// crate** (the crate that owns `main.rs`). Subsecond only remaps function
/// symbols it attributes to the tip crate; a generic dispatcher monomorphised
/// from `r2e-core` is *not* remapped — its jump-table lookup misses and
/// hot-patches never reach the rebuilt `App::build`. Because a `macro_rules!`
/// expands at the call site, the `__r2e_server` function it emits lives in the
/// user's crate, so patches apply. Without `dev-reload` the macro simply calls
/// [`launch::<A>()`](r2e_core::launch).
///
/// [`app_main!`] compiles the canonical `src/app.rs` source directly in the
/// binary. That keeps `App::build`, controllers, and services in the tip crate
/// while `lib.rs` includes the same source for integration tests.
///
/// `App::setup` runs **once** (its `Env` survives hot-patches); `App::build`
/// and serve re-run on every patch, and `build`'s `load_config` re-reads
/// `application.yaml` per patch so config edits apply on the next patch.
///
/// # Tracing
///
/// Boot logs are captured before `App::setup` (under `dev-reload`, once,
/// outside the patch loop) and `build_state()` installs the subscriber from
/// the `tracing:` section, replaying them; a boot that fails before the
/// install prints them to stderr ahead of the error. There is no
/// `tracing = …` argument any more (`tracing.enabled: false` installs
/// nothing) — see `docs/migration/tracing-single-path.md`.
#[macro_export]
macro_rules! launch {
    ($app:ty, tracing = $tracing:expr) => {
        ::core::compile_error!(
            "`tracing = …` was removed: the subscriber is installed by `build_state()` from the `tracing:` section (`tracing.enabled: false` to install nothing) — see docs/migration/tracing-single-path.md"
        )
    };
    ($app:ty) => {
        async {
            #[cfg(not(feature = "dev-reload"))]
            {
                $crate::launch::<$app>().await
            }
            #[cfg(feature = "dev-reload")]
            {
                // The boot-log handle of the first cycle: released once that
                // cycle's build finished (its `build_state()` installed the
                // subscriber and replayed the logs) or failed (dropping it
                // then prints the buffered lines to stderr).
                static __R2E_BOOT_LOGS: ::std::sync::Mutex<
                    ::core::option::Option<$crate::r2e_tracing::BootLogs>,
                > = ::std::sync::Mutex::new(::core::option::Option::None);

                // Concrete, named function expanded into the *tip* crate.
                // Subsecond can discover and remap it, so each hot-patch
                // re-runs the rebuilt `App::build`. The closure handed to the
                // loop stays non-capturing (a ZST) so `HotFn` dispatches
                // through the jump table.
                async fn __r2e_server(__env: <$app as $crate::App>::Env) {
                    ::std::eprintln!("[r2e dev-reload] (re)building app");
                    // A failing `build` must not kill the loop: report it and
                    // wait for the next hot-patch to fix it.
                    let __built =
                        <$app as $crate::App>::build($crate::AppBuilder::new(), __env).await;
                    ::core::mem::drop(
                        __R2E_BOOT_LOGS
                            .lock()
                            .unwrap_or_else(::std::sync::PoisonError::into_inner)
                            .take(),
                    );
                    let __app = match __built {
                        ::core::result::Result::Ok(__a) => {
                            // The cycle assembled: promote the graph this
                            // cycle staged into the dev-reload caches, so the
                            // next patch may reuse it.
                            $crate::commit_dev_cycle();
                            __a
                        }
                        ::core::result::Result::Err(__e) => {
                            // A failed cycle must leave nothing behind: drop
                            // the staged graph (and the beans it built) and
                            // keep the last successful cycle's caches, so the
                            // next patch neither reuses a broken graph nor
                            // skips its startup lifecycle.
                            $crate::rollback_dev_cycle();
                            ::std::eprintln!("[r2e dev-reload] build failed: {}", __e);
                            return;
                        }
                    };
                    if let ::core::result::Result::Err(__e) =
                        $crate::BootableApp::serve_auto(__app).await
                    {
                        ::std::eprintln!("[r2e dev-reload] serve failed: {}", __e);
                    }
                }

                // Same ordering as the non-dev arm: capture first, so
                // `setup`'s logs reach the subscriber `build_state()` installs.
                let __boot = $crate::r2e_tracing::capture_boot_logs();
                // `setup` runs once, before the loop — a failure there is
                // fatal and propagates out of `launch!` like the non-dev arm
                // (dropping `__boot` prints what it buffered).
                let __env = match <$app as $crate::App>::setup().await {
                    ::core::result::Result::Ok(__e) => __e,
                    ::core::result::Result::Err(__e) => return ::core::result::Result::Err(__e),
                };
                *__R2E_BOOT_LOGS
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner) =
                    ::core::option::Option::Some(__boot);
                // Enable the process-global dev-reload caches (bean-graph
                // fingerprinting, instance reuse, lifecycle skip): they must
                // engage only under the actual hot-patch loop, never in a
                // process that merely compiled the feature.
                $crate::devtools::mark_hot_reload_loop();
                $crate::devtools::serve_with_hotreload_env(__env, |__e| __r2e_server(__e)).await;
                ::core::result::Result::<(), $crate::BootError>::Ok(())
            }
        }
    };
}

/// Convenience type aliases that depend on types from optional sub-crates.
pub mod types {
    pub use r2e_core::types::*;

    /// Paginated JSON result — `Result<Json<Page<T>>, HttpError>`.
    ///
    /// ```ignore
    /// #[get("/users")]
    /// async fn list(&self, pageable: Pageable) -> PagedResult<User> {
    ///     Ok(Json(self.service.list(pageable).await?))
    /// }
    /// ```
    pub type PagedResult<T> = Result<r2e_core::http::Json<r2e_core::Page<T>>, r2e_core::HttpError>;
}

/// Unified prelude — import everything with `use r2e::prelude::*`.
///
/// Includes the core prelude plus types from all enabled feature crates.
pub mod prelude {
    pub use crate::types::*;
    pub use r2e_core::prelude::*;

    #[cfg(feature = "security")]
    pub use r2e_security::prelude::*;

    #[cfg(feature = "secrets")]
    pub use r2e_secrets::prelude::*;

    // The two data backends deliberately export mirrored names (`DbPool`,
    // `DbTx`, `Tx`, `DataSourceHealth`, `TenantPools`, `TenantTx`), so their
    // preludes can only join the app prelude when exactly one backend is
    // enabled — with both, every use of a mirrored name would trip the
    // deny-by-default `ambiguous_glob_imports` lint in the app. A
    // dual-backend build keeps the backend-unique names here and imports the
    // mirrored ones from `r2e::r2e_data_sqlx` / `r2e::r2e_data_diesel`.
    #[cfg(all(feature = "data-sqlx", not(feature = "data-diesel")))]
    pub use r2e_data_sqlx::prelude::*;

    #[cfg(all(feature = "data-diesel", not(feature = "data-sqlx")))]
    pub use r2e_data_diesel::prelude::*;

    #[cfg(all(feature = "data-sqlx", feature = "data-diesel"))]
    pub use r2e_data_diesel::{DieselDataSource, DieselTx};
    #[cfg(all(feature = "data-sqlx", feature = "data-diesel"))]
    pub use r2e_data_sqlx::{SqlxDataSource, SqlxTx};

    #[cfg(feature = "events")]
    pub use r2e_events::prelude::*;

    #[cfg(feature = "scheduler")]
    pub use r2e_scheduler::prelude::*;

    #[cfg(feature = "events-iggy")]
    pub use r2e_events_iggy::prelude::*;

    #[cfg(feature = "events-kafka")]
    pub use r2e_events_kafka::prelude::*;

    #[cfg(feature = "events-pulsar")]
    pub use r2e_events_pulsar::prelude::*;

    #[cfg(feature = "events-rabbitmq")]
    pub use r2e_events_rabbitmq::prelude::*;

    #[cfg(feature = "utils")]
    pub use r2e_utils::prelude::*;

    #[cfg(feature = "oidc")]
    pub use r2e_oidc::prelude::*;

    #[cfg(feature = "openfga")]
    pub use r2e_openfga::prelude::*;

    #[cfg(feature = "grpc")]
    pub use r2e_grpc::prelude::*;

    #[cfg(feature = "mcp")]
    pub use r2e_mcp::prelude::*;

    #[cfg(feature = "openapi")]
    pub use r2e_openapi::schemars::JsonSchema;
}
