use super::super::add::{GRPC_BUILD_DEP_VERSION, R2E_DEP_VERSION, TEST_DEP_VERSION};
use super::super::new_project::{DbKind, ProjectOptions};

/// Rust identifier for the crate (Cargo maps `-` to `_` in target names).
fn crate_ident(name: &str) -> String {
    name.replace('-', "_")
}

/// PascalCase name of the generated `App` struct, derived from the crate name.
/// Single source of truth so the generated lib.rs, main.rs, integration test,
/// and AGENTS.md can never disagree on what the app struct is called.
fn app_ident(name: &str) -> String {
    super::to_pascal_case(&crate_ident(name))
}

pub fn cargo_toml(opts: &ProjectOptions) -> String {
    let mut r2e_features = Vec::new();
    if opts.auth {
        r2e_features.push("security");
    }
    if opts.openapi {
        r2e_features.push("openapi");
    }
    if opts.events {
        r2e_features.push("events");
    }
    if opts.metrics {
        r2e_features.push("prometheus");
    }
    if opts.scheduler {
        r2e_features.push("scheduler");
    }
    match &opts.db {
        Some(DbKind::Sqlite) => r2e_features.push("sqlx-sqlite"),
        Some(DbKind::Postgres) => r2e_features.push("sqlx-postgres"),
        Some(DbKind::Mysql) => r2e_features.push("sqlx-mysql"),
        None => {}
    }
    if opts.grpc {
        r2e_features.push("grpc");
        // Reflection is on by default: the descriptor set is wired
        // automatically by r2e-grpc-build, so `grpcurl list` just works.
        r2e_features.push("grpc-reflection");
    }

    let features_str = if r2e_features.is_empty() {
        String::new()
    } else {
        format!(
            ", features = [{}]",
            r2e_features
                .iter()
                .map(|f| format!("\"{}\"", f))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };

    let db_dep = match &opts.db {
        Some(DbKind::Sqlite) => {
            "\nsqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"sqlite\"] }"
        }
        Some(DbKind::Postgres) => {
            "\nsqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"postgres\"] }"
        }
        Some(DbKind::Mysql) => {
            "\nsqlx = { version = \"0.8\", features = [\"runtime-tokio\", \"mysql\"] }"
        }
        None => "",
    };

    let openapi_dep = if opts.openapi {
        "\nschemars = \"1\""
    } else {
        ""
    };

    // Generated proto code references `::tonic`, `::tonic_prost`, `::prost`.
    let grpc_deps = if opts.grpc {
        r#"
tonic = "~0.14"
tonic-prost = "~0.14"
prost = "~0.14""#
    } else {
        ""
    };

    let grpc_build_deps = if opts.grpc {
        format!(
            r#"
[build-dependencies]
r2e-grpc-build = "{GRPC_BUILD_DEP_VERSION}"
"#
        )
    } else {
        String::new()
    };

    let name = &opts.name;

    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

[features]
dev-reload = ["r2e/dev-reload"]

[dependencies]
r2e = {{ version = "{R2E_DEP_VERSION}"{features_str} }}
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
tracing = "0.1"
tracing-subscriber = {{ version = "0.3", features = ["env-filter"] }}{db_dep}{openapi_dep}{grpc_deps}

[dev-dependencies]
r2e-test = "{TEST_DEP_VERSION}"
{grpc_build_deps}"#
    )
}

/// A small dedicated MCP adapter registered after the bean graph is built.
pub fn mcp_service_rs(facade: bool) -> String {
    let imports = if facade {
        "use r2e::prelude::*;"
    } else {
        "use r2e_core::prelude::{controller, routes, tool, ObjectParams};\nuse r2e_mcp::Params;"
    };
    format!(
        "{imports}\n{}",
        r#"use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema, ObjectParams)]
pub struct EchoInput {
    /// Text returned by the example tool.
    pub message: String,
}

#[controller]
pub struct McpTools;

#[routes]
impl McpTools {
    /// Echo text back to the MCP client.
    #[tool(read_only)]
    async fn echo(&self, Params(input): Params<EchoInput>) -> String {
        input.message
    }
}
"#
    )
}

/// The canonical application source (`app.rs`). Both `lib.rs` (tests) and the
/// binary tip crate (via `app_main!`) compile this exact source so there
/// is one `App` declaration without hiding hot code behind a library boundary.
pub fn app_rs(opts: &ProjectOptions) -> String {
    let mut imports = String::from("use r2e::prelude::*;\n");

    if opts.openapi {
        imports.push_str("use r2e::r2e_openapi::OpenApiPlugin;\n");
    }
    if opts.metrics {
        imports.push_str("use r2e::r2e_prometheus::Prometheus;\n");
    }
    if opts.scheduler {
        imports.push_str("use r2e::r2e_scheduler::Scheduler;\n");
        // Scheduler runs tick bodies on the shared pool from the Executor plugin.
        imports.push_str("use r2e::r2e_executor::Executor;\n");
    }
    if opts.grpc {
        imports.push_str("use r2e::r2e_grpc::{AppBuilderGrpcExt, GrpcServer};\n");
    }
    if opts.auth {
        imports.push_str("use std::sync::Arc;\n");
        imports
            .push_str("use r2e::r2e_security::{JwksCache, JwtClaimsValidator, SecurityConfig};\n");
    }

    imports.push_str("\npub mod controllers;\npub mod env;\n");
    if opts.grpc {
        imports.push_str("pub mod grpc;\n");
    }
    imports.push('\n');
    imports.push_str("use controllers::hello::HelloController;\n");
    imports.push_str("use env::{setup_env, AppEnv};\n");
    if opts.grpc {
        imports.push_str("use grpc::GreeterService;\n");
    }

    // Producers — construct config-driven beans that feed the DI graph.
    // Each `#[producer] async fn foo(...)` generates a `Foo` bean type
    // registered below with `.register::<Foo>()`.
    let mut producers = String::new();
    if let Some(db) = &opts.db {
        let pool_ty = match db {
            DbKind::Sqlite => "sqlx::SqlitePool",
            DbKind::Postgres => "sqlx::PgPool",
            DbKind::Mysql => "sqlx::MySqlPool",
        };
        producers.push_str(&format!(
            r#"
// Fallible producer: an unreachable database is an operational boot failure,
// so it flows into `BootError` — one `error:` line and exit code 1 — instead
// of a panic with a backtrace.
#[producer]
async fn create_pool(
    #[config("database.url")] url: String,
) -> Result<{pool_ty}, sqlx::Error> {{
    {pool_ty}::connect(&url).await
}}
"#
        ));
    }
    if opts.auth {
        producers.push_str(
            r#"
// Fallible producer: an IdP that will not answer is an operational boot
// failure, reported as one `error:` line with exit code 1.
#[producer]
async fn jwt_validator(
    #[config("security.jwt.jwks-url")] jwks_url: String,
    #[config("security.jwt.issuer")] issuer: String,
    #[config("security.jwt.audience")] audience: String,
) -> Result<Arc<JwtClaimsValidator>, BootError> {
    let config = SecurityConfig::new(jwks_url, issuer, audience);
    let jwks = Arc::new(JwksCache::new(config.clone()).await?);
    Ok(Arc::new(JwtClaimsValidator::new(jwks, config)))
}
"#,
        );
    }

    // Builder chain. Beans are `.provide()`-d or `.register()`-ed and plugins
    // are `.plugin()`-installed before `.try_build_state().await?`, which infers the
    // application state from the provision list and runs the plugin builds.
    // Controllers are registered afterward.
    let mut lines: Vec<String> = Vec::new();
    lines.push("        Ok(b".to_string());

    if opts.scheduler {
        lines.push("            .plugin(Scheduler)".to_string());
        lines.push("            .plugin(Executor)".to_string());
    }
    if opts.grpc {
        lines.push(
            "            .plugin(GrpcServer::on_port(\"0.0.0.0:50051\").with_reflection())"
                .to_string(),
        );
    }
    // serve_auto() reads server.host/server.port, so config is always loaded.
    lines.push("            .load_config::<()>()".to_string());
    if opts.events {
        lines.push("            .provide(LocalEventBus::new())".to_string());
    }
    if opts.db.is_some() {
        lines.push("            .register::<CreatePool>()".to_string());
    }
    if opts.auth {
        lines.push("            .register::<JwtValidator>()".to_string());
    }

    lines.push("            .plugin(Health)".to_string());
    // The subscriber comes from `app_main!`; this is the per-request span.
    lines.push("            .plugin(HttpTrace::new())".to_string());

    if opts.openapi {
        // Reads the `openapi:` section of application.yaml.
        lines.push("            .plugin(OpenApiPlugin::default())".to_string());
    }
    if opts.metrics {
        lines.push("            .plugin(Prometheus::new())".to_string());
    }

    lines.push("            .try_build_state()".to_string());
    lines.push("            .await?".to_string());
    lines.push("            .register_controller::<HelloController>()".to_string());
    if opts.grpc {
        lines.push("            .register_grpc_service::<GreeterService>()".to_string());
    }

    // Close the `Ok(` opened on the first line.
    if let Some(last) = lines.last_mut() {
        last.push(')');
    }

    let builder = lines.join("\n");
    let app_name = app_ident(&opts.name);

    format!(
        r#"{imports}{producers}
/// The application. This one source file is compiled by `lib.rs` for tests
/// and directly by the binary tip crate through `app_main!`.
pub struct {app_name};

impl App for {app_name} {{
    /// Long-lived resources built once. Keep their definitions and setup in
    /// `env.rs`: `r2e dev` treats that file as a cold restart boundary.
    type Env = AppEnv;

    /// A failure here aborts boot with a single error line — never
    /// `process::exit`, which would kill the test binary too.
    async fn setup() -> Result<AppEnv, BootError> {{
        setup_env().await
    }}

    /// Re-run on every hot-patch: assemble the app on the given builder.
    async fn build(b: AppBuilder, _env: Self::Env) -> Result<impl BootableApp, BootError> {{
{builder}
    }}
}}
"#
    )
}

/// Thin library target used by integration tests. `app.rs` stays the only
/// textual declaration of the application.
pub fn lib_rs() -> &'static str {
    "// #![recursion_limit = \"512\"]  // uncomment if you register more than ~127 beans\ninclude!(\"app.rs\");\n"
}

/// Cold, process-lifetime resources. Changes here must restart the process
/// instead of being applied to an already allocated `App::Env` value.
pub fn env_rs() -> &'static str {
    r#"/// Resources that survive hot-patches.
///
/// Add pools, buses, clients, and shared channels here. `r2e dev` performs a
/// full restart when this file changes so an old value is never passed across
/// an incompatible struct layout.
#[derive(Clone, Default)]
pub struct AppEnv;

pub async fn setup_env() -> Result<AppEnv, r2e::BootError> {
    Ok(AppEnv)
}
"#
}

/// Thin binary entry point. `app_main!` includes the canonical `src/app.rs`
/// source in the binary tip crate, generates `main`, and launches the app.
pub fn main_rs(opts: &ProjectOptions) -> String {
    let app_name = app_ident(&opts.name);
    format!(
        "// #![recursion_limit = \"512\"]  // uncomment if you register more than ~127 beans\nr2e::app_main!({app_name});\n"
    )
}

/// Integration test booting the real application — the same unit `main()`
/// launches.
pub fn app_test(opts: &ProjectOptions) -> String {
    let ident = crate_ident(&opts.name);
    let app_name = app_ident(&opts.name);
    format!(
        r#"//! Integration tests boot the real application — the same unit
//! `main()` launches. See AGENTS.md for the testing rules.

use r2e_test::TestApp;

#[r2e::test(app = {ident}::{app_name})]
async fn hello_works(app: TestApp) {{
    let resp = app.get("/").send().await;
    resp.assert_ok();
    assert_eq!(resp.text(), "Hello, World!");
}}

#[r2e::test(app = {ident}::{app_name})]
async fn health_works(app: TestApp) {{
    app.get("/health").send().await.assert_ok();
}}
"#
    )
}

pub fn application_yaml(opts: &ProjectOptions) -> String {
    let name = &opts.name;
    let mut yaml = format!(
        r#"app:
  name: "{name}"

# Read by serve_auto()
server:
  port: 3000
  # The app's external origin — used to derive OAuth resource URIs (e.g. by
  # the MCP auth layer). Uncomment when deployed behind a public hostname.
  # public-url: https://api.example.com
"#
    );

    if let Some(db) = &opts.db {
        yaml.push('\n');
        match db {
            DbKind::Sqlite => {
                yaml.push_str("database:\n  url: \"sqlite:data.db?mode=rwc\"\n");
            }
            DbKind::Postgres => {
                yaml.push_str("database:\n  url: \"${DATABASE_URL}\"\n  pool-size: 10\n");
            }
            DbKind::Mysql => {
                yaml.push_str("database:\n  url: \"${DATABASE_URL}\"\n  pool-size: 10\n");
            }
        }
    }

    if opts.auth {
        yaml.push_str(
            "\nsecurity:\n  jwt:\n    issuer: \"my-app\"\n    audience: \"my-app\"\n    jwks-url: \"${JWKS_URL}\"\n",
        );
    }

    if opts.grpc {
        yaml.push_str("\ngrpc:\n  port: 50051\n");
    }

    if opts.openapi {
        yaml.push_str(&format!(
            "\n# Read by OpenApiPlugin::default()\nopenapi:\n  title: \"{name}\"\n  version: \"0.1.0\"\n  docs-ui: true   # Swagger UI at /docs\n"
        ));
    }

    yaml
}

pub fn hello_controller() -> &'static str {
    r#"use r2e::prelude::*;

#[controller(path = "/")]
pub struct HelloController;

#[routes]
impl HelloController {
    #[get("/")]
    async fn hello(&self) -> &'static str {
        "Hello, World!"
    }
}
"#
}

/// Agent-facing instructions dropped into every generated project.
/// Keeps AI coding assistants on the idiomatic R2E path instead of
/// falling back to raw axum patterns.
pub fn agents_md(opts: &ProjectOptions) -> String {
    let ident = crate_ident(&opts.name);
    let app_name = app_ident(&opts.name);
    format!(
        r#"# AGENTS.md — working on this R2E project

This project uses [R2E](https://github.com/Plawn/r2e), a Quarkus-like
ergonomic layer over axum: declarative controllers, compile-time DI, and
zero runtime reflection. R2E wraps axum — **always reach for the R2E
construct first**; dropping to raw axum forfeits DI, guards, interceptors,
OpenAPI, and TestApp integration. The full AI-facing API reference is
exported in this project under `docs/r2e/`: read `docs/r2e/llm.txt` first
(golden rules + a routing table "task → topic"), then only the
`docs/r2e/llm/<topic>.md` files it maps your task to. It matches the R2E
version this project was scaffolded with; after upgrading R2E, refresh it with
`r2e docs --llm --export` (`r2e doctor` warns when the copy is stale).

## Architecture rules

- **App trait**: the whole app is assembled once in `src/app.rs` in
  `impl App for {app_name}` — `setup`/`build` return
  `Result<_, BootError>` (`?` on anything fallible; a failure aborts boot with
  one error line instead of `process::exit`), and
  long-lived resources and setup helpers go in `src/env.rs`. `lib.rs` includes
  `app.rs` for tests; `r2e::app_main!({app_name})` includes the same file into
  the binary tip crate and generates `main`. Add controllers/beans/plugins inside `build` —
  never in `main.rs`, and never build a second `AppBuilder`.
- **State is inferred**: there is no state struct. `.provide(bean)` /
  `.register::<T>()` before `.try_build_state().await?`; inject by type with
  `#[inject]` fields. A missing bean is a compile error at
  `register_controller()`.
- **Endpoints are controllers**: a `#[controller(path = "...")]` struct +
  `#[routes]` impl per resource. New endpoint → new method on a controller
  (or a new controller registered in `App::build`).

## Do X, not Y (axum habits to avoid)

| You want | Do NOT write | Write instead |
|---|---|---|
| Auth on a route | A custom `FromRequestParts` extractor | `#[inject(identity)] user: AuthenticatedUser` |
| Public routes on a protected controller | Optional extractors everywhere | `#[anonymous]` on the route (fail-closed) |
| Authorization | Middleware / in-handler `if` | A `Guard` (`#[guard(...)]`) or `#[roles("admin")]` |
| Catch-all / proxy | `Router::fallback(handler)` | `#[fallback]` or `#[any("/prefix/{{*path}}")]` route |
| Shared services | `State<Arc<...>>` | `.provide()` / `.register::<T>()` + `#[inject]` |
| Config values | `std::env` / lazy statics | `#[config("key")]` or typed `ConfigProperties` sections |
| Logging/timing/caching | Tower middleware per concern | `#[intercept(Logged::info())]` / `Timed` / `Cache` |
| Background jobs | a bare runtime `spawn` in main | `#[scheduled(every = "5m")]` methods |
| A detached task, a sleep, a timer | depending on the runtime crate directly | `r2e::rt::spawn` / `rt::sleep` / `rt::interval` |
| Errors | Hand-rolled `IntoResponse` | `HttpError` or `#[derive(ApiError)]` |

## Testing rules

- Integration tests boot the **real app**:
  `#[r2e::test(app = {ident}::{app_name})] async fn t(app: TestApp)`.
  Never re-declare controllers or routers in tests.
- `.as_user("alice", &["admin"])` mints a valid JWT (no IdP needed).
- Pin mocks / patch config in the boot hook:
  `#[r2e::test(app = {ident}::{app_name}, with = |b| b.override_bean(MockMailer::new())
  .override_config_value("database.url", url))]`.
- Test-profile config goes in `application-test.yaml` (auto-overlaid).
- Tests live in `tests/`, one file per feature area.

## Commands

- `cargo check` / `cargo test` — verify.
- `r2e generate controller <Name>` — scaffold a controller.
- `r2e routes` — list registered routes. `r2e doctor` — diagnose setup.
- `r2e dev` — run with hot reload.
"#
    )
}

/// Claude Code reads CLAUDE.md; keep a single source of truth by importing
/// the tool-agnostic AGENTS.md.
pub fn claude_md() -> &'static str {
    "@AGENTS.md\n"
}

/// `.claude/skills/r2e/SKILL.md` — a Claude Code skill routing agents to the
/// exported reference instead of guessing R2E APIs.
pub fn r2e_skill_md() -> &'static str {
    r#"---
name: r2e
description: Use when writing or changing R2E (Rust web framework) code — controllers, beans, plugins, guards, config, tests. Routes to the version-matched R2E reference exported under docs/r2e/.
---

# R2E reference

R2E is a Quarkus-like layer over axum with compile-time DI. Do not guess its
APIs from axum or from memory: the framework changes fast and this project
carries the reference for the exact version it depends on.

1. Read `docs/r2e/llm.txt` — golden rules and the routing table.
2. Match your task to the routing table and read only the
   `docs/r2e/llm/<topic>.md` files it points to (each lists its own
   `requires:` prerequisites in its front matter).
3. Prefer the R2E construct over raw axum in every case the reference covers.

`docs/r2e/llm-full.txt` is not exported; if you need the whole reference in
one document run `r2e docs --llm --full`. After an R2E upgrade, refresh the
exported copy with `r2e docs --llm --export`.
"#
}

pub fn greeter_proto(project_name: &str) -> String {
    // Proto packages allow neither `-` nor other non-identifier characters.
    let package = crate_ident(project_name);
    format!(
        r#"syntax = "proto3";

package {package};

service Greeter {{
  rpc SayHello (HelloRequest) returns (HelloReply);
}}

message HelloRequest {{
  string name = 1;
}}

message HelloReply {{
  string message = 1;
}}
"#
    )
}

pub fn build_rs() -> &'static str {
    r#"fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Compiles every .proto under proto/ and generates the aggregated module
    // consumed via `r2e::r2e_grpc::include_protos!()`. Dropping a new .proto
    // in proto/ is picked up automatically — no changes needed here.
    r2e_grpc_build::compile()
}
"#
}

/// gRPC module root (`src/grpc/mod.rs`): the single shared `proto` module
/// (every service file in the directory reaches it via `super::proto`) plus
/// the scaffolded service module. `r2e generate grpc-service` appends
/// further `pub mod <name>;` lines to this file.
pub fn grpc_mod_rs() -> &'static str {
    r#"// One Rust module per proto package, plus `FILE_DESCRIPTOR_SET` (used by
// gRPC server reflection) — all generated by build.rs from proto/*.proto.
// Shared by every service module in this directory (via `super::proto`).
pub mod proto {
    r2e::r2e_grpc::include_protos!();
}

pub mod greeter;
pub use greeter::GreeterService;
"#
}

/// Scaffolded gRPC service (`src/grpc/greeter.rs`), implementing the
/// `Greeter` service from `proto/greeter.proto`.
pub fn grpc_greeter_rs(project_name: &str) -> String {
    let package = crate_ident(project_name);
    format!(
        r#"use r2e::prelude::*;

use super::proto;
use proto::{package}::{{HelloReply, HelloRequest}};

#[controller]
pub struct GreeterService;

#[grpc_routes(proto::{package}::greeter_server::Greeter, descriptor = proto::FILE_DESCRIPTOR_SET)]
impl GreeterService {{
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {{
        let name = &request.get_ref().name;
        Ok(tonic::Response::new(HelloReply {{
            message: format!("Hello {{name}}!"),
        }}))
    }}
}}
"#
    )
}
