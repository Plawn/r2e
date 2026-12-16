# Feature 17 — gRPC

## TL;DR

Native gRPC with the same developer experience as HTTP controllers: `#[inject]`, `#[config]`, and interceptors, all wired at compile time. Proto setup is automagic: a one-line `build.rs` (`r2e_grpc_build::compile()`) compiles every `.proto` under `proto/` and `r2e::r2e_grpc::include_protos!()` includes the generated modules (plus a combined `FILE_DESCRIPTOR_SET` for reflection) — `r2e add grpc` scaffolds the whole thing. Annotate a service impl with `#[grpc_routes]` (analogous to `#[routes]`) — construction goes through `ContextConstruct` from the bean graph. Install the `GrpcServer` plugin before `build_state()`; transport is either a dedicated port or multiplexed on the HTTP port. A vertical slice can own its services with `#[module(grpc_services(...))]`, which is the only way for a service to inject the module's private beans.


## Goal

Provide native gRPC support with the same developer experience as HTTP controllers: `#[inject]`, `#[config]`, and interceptors — all wired at compile time.

## Key Concepts

### GrpcServer

Plugin to install in `AppBuilder` before `build_state()`. Two transport modes are available: dedicated port or multiplexed on the same port as HTTP.

### `#[grpc_routes]`

Attribute macro analogous to `#[routes]` for gRPC services. It generates a wrapper that implements the tonic service trait, with controller construction via `ContextConstruct` (built from the bean context, by type) and interceptor wrapping.

### Dependency Injection

gRPC services support the same injection as HTTP controllers: `#[inject]` for app-scoped fields and `#[config("key")]` for configuration.

## Usage

### 1. Configuration

> `r2e add grpc` scaffolds everything in this section (plus `build.rs`, a
> sample `proto/greeter.proto`, and a `src/grpc.rs` service skeleton).

Enable the gRPC feature (`grpc-reflection` too if you want `grpcurl list`
to work out of the box):

```toml
r2e = { version = "0.3", features = ["grpc", "grpc-reflection"] }
```

Add the runtime dependencies the generated proto code references, and the
`r2e-grpc-build` build helper:

```toml
[dependencies]
tonic = "~0.14"
tonic-prost = "~0.14"
prost = "~0.14"

[build-dependencies]
r2e-grpc-build = "0.3"
```

### 2. Defining a Proto File

Create a `proto/` directory at the project root with the service definition:

```protobuf
// proto/greeter.proto
syntax = "proto3";

package greeter;

service Greeter {
  rpc SayHello (HelloRequest) returns (HelloReply);
  rpc SayHelloAdmin (HelloRequest) returns (HelloReply);
}

message HelloRequest {
  string name = 1;
}

message HelloReply {
  string message = 1;
}
```

### 3. Build Script

One line — `r2e_grpc_build::compile()` finds every `.proto` under `proto/`
(recursively), compiles them, and emits an aggregated module plus the
combined encoded `FileDescriptorSet` for server reflection. The directory is
registered with `cargo:rerun-if-changed`, so dropping a new `.proto` file is
all it takes — `build.rs` never changes again:

```rust
// build.rs
fn main() -> Result<(), Box<dyn std::error::Error>> {
    r2e_grpc_build::compile()
}
```

The generated code produces a server trait (`greeter_server::Greeter`) and message types (`HelloRequest`, `HelloReply`).

For custom setups, `ProtoCompiler` exposes the knobs:

```rust
// build.rs
fn main() -> Result<(), Box<dyn std::error::Error>> {
    r2e_grpc_build::ProtoCompiler::new()
        .proto_dir("api/proto")                                        // default: proto/
        .configure(|b| b.type_attribute(".", "#[derive(serde::Serialize)]"))  // tonic_prost_build::Builder
        .compile()
}
```

### 4. Including the Generated Code

`include_protos!()` brings in everything the build script generated: one Rust
module per proto package (dotted packages become nested modules) and a
`FILE_DESCRIPTOR_SET` constant for reflection:

```rust
pub mod proto {
    r2e::r2e_grpc::include_protos!();
}

use proto::greeter::{HelloReply, HelloRequest};   // package `greeter` → module `greeter`
```

### 5. Implementing a gRPC Service

A gRPC service in R2E follows the same pattern as an HTTP controller:

1. Define a struct with bare `#[controller]` — a gRPC service is state-only (no path); its `#[inject]` fields resolve from the bean graph by type
2. Implement the tonic service trait with `#[grpc_routes(path::to::ServiceTrait)]`

```rust
use r2e::prelude::*;
use r2e::r2e_grpc::{GrpcServer, AppBuilderGrpcExt};

#[controller]
pub struct GreeterService {
    #[inject] greeting_prefix: GreetingPrefix,
}

#[grpc_routes(proto::greeter::greeter_server::Greeter)]
impl GreeterService {
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        let name = &request.get_ref().name;
        let reply = HelloReply {
            message: format!("{} {}!", self.greeting_prefix.0, name),
        };
        Ok(tonic::Response::new(reply))
    }

    async fn say_hello_admin(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        let name = &request.get_ref().name;
        let reply = HelloReply {
            message: format!("[ADMIN] {} {}!", self.greeting_prefix.0, name),
        };
        Ok(tonic::Response::new(reply))
    }
}
```

#### What `#[grpc_routes]` Generates

The macro produces:

- A wrapper struct `__R2eGrpc<Name><S, W>` holding the service core (built once via `ContextConstruct`), one shared copy of the application state and the prebuilt guard/interceptor sets
- An `#[async_trait]` implementation of the tonic service trait (e.g., `Greeter`), associated stream types included
- An implementation of `GrpcService<S, W>` — generic over the state `S`, with an inference-only witness `W` like `Controller<S, W>` / `McpService<S, W>` — that wires everything into the builder via `add_to_routes(Routes, &S, &Arc<BeanContext>)`. Each registered service folds into a single `tonic::service::Routes` collection (wrapped in `CaptureMethodPath`, which records the real method path), drained once by the `GrpcServer` plugin at serve time

Each call goes through the pipeline: the tonic request is turned into an HTTP request head (`http::request::Parts`: `POST`, uri `/<package.Service>/<Method>`, metadata moved into the headers without copying, extensions moved, `ConnectInfo` from the peer address unless one is already there; no `MetadataMap` copy — an extractor wanting the tonic view builds `MetadataMap::from_headers(parts.headers.clone())`) → the struct request scope (`#[inject(identity)]` / `#[inject(request)]` fields) and any identity parameter are extracted through `FromRequestPartsVia<S, M>`, exactly as on an HTTP route → guards (against `GuardContext::from_parts` over that head) → the tonic request is rebuilt → interceptors → the method, on the per-call façade. All of it runs before a server stream opens. A missing extractor bean (the `Arc<JwtClaimsValidator>` behind `AuthenticatedUser`) is a compile error at `register_grpc_service`.

### 6. Dependency Injection

gRPC services support the same injection as HTTP controllers:

```rust
#[controller]
pub struct UserGrpcService {
    #[inject] user_service: UserService,
    #[inject] event_bus: LocalEventBus,
    #[config("app.name")] app_name: String,
}
```

- `#[inject]` — resolved from the bean graph by type (services, pools, shared types)
- `#[config("key")]` — resolved from `R2eConfig` (itself a bean in the graph)

The service core is constructed once from the bean context via `ContextConstruct` (by type) and shared across requests.

### 7. Interceptors

Apply interceptors at the impl or method level, just like for HTTP:

```rust
#[grpc_routes(proto::greeter::greeter_server::Greeter)]
#[intercept(Logged::info())]
impl GreeterService {
    #[intercept(Timed::default())]
    async fn say_hello(
        &self,
        request: tonic::Request<HelloRequest>,
    ) -> Result<tonic::Response<HelloReply>, tonic::Status> {
        // ...
    }
}
```

Interceptors wrap the method body, not the tonic handler. The wrapping order is the same as for HTTP: logged > timed > user-defined > method body.

### 8. Plugin Installation

The `GrpcServer` plugin must be installed **before** `build_state()`:

```rust
use r2e::r2e_grpc::{GrpcServer, AppBuilderGrpcExt};

#[r2e::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prefix = GreetingPrefix("Hello".to_string());

    let app = AppBuilder::new()
        .plugin(GrpcServer::on_port("0.0.0.0:50051"))
        .provide(prefix)
        .build_state()
        .await
        .register_grpc_service::<GreeterService>();

    tracing::info!("HTTP sur :3000, gRPC sur :50051");
    app.serve("0.0.0.0:3000").await
}
```

`build_state()` takes no type arguments and is async — `.await` it. Register gRPC services **after** `build_state()` with `.register_grpc_service::<S>()` — the gRPC analog of `.register_controller()` for HTTP (both are extension-trait methods on the built phase). Like its HTTP counterpart, it compile-checks the service's dependencies: a bean read by an `#[inject]` field or an `#[intercept(...)]` spec but never provided is a compile error at the registration line, not a startup panic.

### 9. Services owned by a feature module

A vertical slice declares its gRPC services next to its controllers, with
`grpc_services(...)` in `#[module]`:

```rust
#[derive(Clone)]
pub struct GreetingRepo;          // module-private: never exported

#[bean]
impl GreetingRepo {
    fn new() -> Self { Self }
}

#[controller]
pub struct GreeterService {
    #[inject] repo: GreetingRepo, // a PRIVATE bean of the module
}

#[grpc_routes(proto::greeter::greeter_server::Greeter)]
impl GreeterService { /* ... */ }

#[module(
    providers(GreetingRepo),
    grpc_services(GreeterService),
    controllers(GreetingController),   // HTTP routes of the same slice
)]
pub struct GreetingModule;

let app = AppBuilder::new()
    .plugin(GrpcServer::on_port("0.0.0.0:50051"))
    .register_module::<GreetingModule>()   // no .register_grpc_service:: needed
    .build_state()
    .await;
```

This is the only way for a gRPC service to inject a module's **private** beans:
`.register_grpc_service::<S>()` checks the service's dependencies against the
*application state*, so its deps would have to be exported. A module-owned
service is checked **module-locally** at `register_module` (deps ⊆ providers ∪
imports, `#[intercept(...)]` spec deps included) and registered by
`build_state()` from the module's retained bean context, right after the
module's controllers.

`grpc_services(...)` implies the `GrpcServer` plugin — the macro appends it to
the module's `requires_plugins`, so forgetting `.plugin(GrpcServer::...)` before
the module is a compile error naming `GrpcServer`. A module may also bring the
plugin itself: `plugins(GrpcServer = GrpcServer::on_port("0.0.0.0:50051"))`.

That check works on the plugin's *provisions*, not on its identity. It is exact
here because `GrpcServer`'s provision (`GrpcMarker`) cannot be constructed
outside r2e-grpc, so `.provide(..)`-ing a look-alike past the compile error is
not possible. The boot-time backstop remains for hand-written `impl
FeatureModule` blocks that declare `Endpoints` without the matching
`RequiredPlugins`: `BeanError::MissingTransportPlugin`, naming the plugin and
the module.

### One owner per service

A gRPC service is registered exactly once. A second registration of the same
service name fails rather than handing tonic two overlapping route sets:

| Duplicate | Where it is caught |
|---|---|
| `grpc_services(S, S)` | compile error from `#[module]` |
| `S` in two modules | boot: `BeanError::DuplicateEndpoint` (a `try_build_state()` error, naming the second module) |
| module `grpc_services(S)` + app-level `.register_grpc_service::<S>()` | panic at the `register_grpc_service` call (modules register first, inside `build_state()`) |

Hand-written `FeatureModule` impls (no macro) must write `type Endpoints = ();`
when the module owns no gRPC service.

## Services added by a plugin

A plugin does not install its own gRPC server: the application installs
`GrpcServer` and chooses the transport. A plugin that brings tonic services
(an SDK embedding its own generated server, for instance) depends on
`GrpcMarker` — the provision of `GrpcServer` — and adds them through it:

```rust
use r2e::r2e_grpc::{GrpcMarker, GrpcTransport};
use r2e::{Plugin, PluginBuildContext, PluginBuildError};
use tonic::server::NamedService;

pub struct Connectors;

impl Plugin for Connectors {
    type Provided = ();
    type Deps = (GrpcMarker,);
    type Config = ();
    type Controllers = ();

    async fn build(
        self,
        (grpc,): Self::Deps,
        _config: Option<Self::Config>,
        _ctx: &mut PluginBuildContext,
    ) -> Result<Self::Provided, PluginBuildError> {
        if *grpc.transport() != GrpcTransport::Multiplexed {
            return Err("Connectors needs GrpcServer::multiplexed()".into());
        }
        grpc.add_service(
            <ConnectorServiceServer<ConnectorImpl> as NamedService>::NAME,
            None, // or Some(FILE_DESCRIPTOR_SET) to list it in reflection
            |routes| routes.add_service(ConnectorServiceServer::new(ConnectorImpl)),
        )?;
        Ok(())
    }
}
```

| Aspect | Behaviour |
|---|---|
| Missing `GrpcServer` | compile error at `build_state()` (`GrpcMarker` is not provided, and is sealed — it cannot be `.provide()`-d by hand) |
| Install order | irrelevant: plugins build in `Deps` order |
| Where to call it | `build`, or a `ctx.after_routes(..)` effect. Both run before either transport takes its services. Later (serve hook, handler): accepted, **not served**, warning logged |
| Duplicate name | `Err(DuplicateService { name })`; the closure is not called, nothing changes. Names are shared with `register_grpc_service` and `grpc_services(..)` |
| Transport | `grpc.transport()` → `&GrpcTransport::{Multiplexed, SeparatePort(addr)}` (`addr` as given to `on_port`) |
| Reflection | pass the descriptor set as the second argument |
| Tests | `app.grpc()` serves these services like the others |

**Path prefix.** The closure owns the tonic `Routes`, so the service can be
nested under a prefix; it then answers at `/{prefix}/pkg.Service/Method`, and
clients carry the prefix in their origin
(`XClient::with_origin(channel, "https://host/acme".parse()?)`):

```rust
grpc.add_service(NAME, None, |routes| {
    let nested = tonic::service::Routes::new(ConnectorServiceServer::new(ConnectorImpl))
        .into_axum_router();
    routes.into_axum_router().nest("/acme", nested).into()
})?;
```

**What does not apply.** A service added this way is plain tonic: r2e guards
(`#[guard]`, `#[roles]`), identity extraction, `#[intercept]` and the
`Rejection` → `Status` projection are generated by `#[grpc_routes]` and do not
run here. Authenticate in the service or with a tonic interceptor.

## Transport Modes

### Separate Port (recommended)

gRPC runs on a dedicated port, HTTP on another:

```rust
AppBuilder::new()
    .plugin(GrpcServer::on_port("0.0.0.0:50051"))
    // ...
    .serve("0.0.0.0:3000")  // HTTP sur :3000
```

When `serve()` starts, the plugin binds the configured address and spawns the tonic server next to the HTTP one (graceful shutdown is tied to the application's shutdown sequence). Clients connect directly to the gRPC port:

```bash
grpcurl -plaintext -d '{"name":"World"}' localhost:50051 greeter.Greeter/SayHello
```

This is the simplest configuration and recommended for most deployments. It avoids content-type routing overhead and allows independent load balancing per protocol.

Under `r2e dev` the gRPC port survives hot-patch cycles like the HTTP one: the server is re-spawned on every cycle from the same bound socket (the dev listener store keys sockets by owner, so gRPC and HTTP on the same address string never share one), and the previous cycle's server has stopped accepting before the new one receives the socket (acknowledged handover), so no connection accepted after the patch is answered with stale services. The wait is fail-open: a previous server that has not acknowledged after 5 s is logged and overridden, and only in that case could it still take a queued connection. Requests already accepted by the old server finish on the old routes.

### Multiplexed (single port)

gRPC and HTTP share the same port, routed by the `content-type` header:

```rust
AppBuilder::new()
    .plugin(GrpcServer::multiplexed())
    // ...
    .serve("0.0.0.0:3000")  // HTTP et gRPC sur :3000
```

Requests with `content-type: application/grpc` (`+proto`, `+json`, …) are routed to the gRPC services; `application/grpc-web*` to the grpc-web arm (see below); others go to the Axum HTTP router. Routing is handled by `MultiplexService`, a Tower service that inspects the content-type header, mounted around the assembled HTTP router at build time.

Since gRPC requires HTTP/2, plaintext clients must use h2c prior knowledge (tonic's default); the HTTP server accepts both HTTP/1.1 and h2c on the shared port.

Use this when infrastructure constraints require a single port (e.g., certain PaaS environments).

### grpc-web (browser clients)

Browser clients (grpc-web, connect-web) speak grpc-web, not gRPC: HTTP/1.1 or HTTP/2, an optional base64 `-text` encoding, and the trailers folded into a final body frame. By default the multiplexer answers `application/grpc-web*` requests with `415 Unsupported Media Type` and logs a warning at boot — never a garbled raw-gRPC response.

Enable it with the `grpc-web` feature (`web` on `r2e-grpc`) and `with_grpc_web()`:

```rust
AppBuilder::new()
    .plugin(GrpcServer::multiplexed().with_grpc_web())
```

The grpc-web arm is `tonic-web` around the same registered routes (interceptors, guards, and reflection included), fronted by a CORS layer. The default policy allows any origin, `POST`/`OPTIONS`, mirrors the requested headers, exposes `grpc-status` / `grpc-message` / `grpc-status-details-bin`, and caches preflights for 24h. Bring your own with `with_grpc_web_cors(CorsLayer)` (`r2e::http::layers::cors::CorsLayer`, tower-http's type). grpc-web preflights — `OPTIONS` whose `access-control-request-headers` names `x-grpc-web` — are routed to that layer, so the app needs no `Cors` plugin for browser gRPC; other preflights keep going to the HTTP router.

`with_grpc_web()` is only honoured by the multiplexed transport; on `on_port` it is ignored with a boot warning. With the feature off nothing changes (no `tonic-web` dependency, 415 as before).

## Combining HTTP and gRPC

A single application can serve HTTP controllers and gRPC services:

```rust
let app = AppBuilder::new()
    .plugin(GrpcServer::on_port("0.0.0.0:50051"))
    .provide(prefix)
    .build_state()
    .await
    .register_grpc_service::<GreeterService>()    // gRPC
    .register_controller::<HealthController>()     // HTTP
    .register_controller::<UserController>();       // HTTP

app.serve("0.0.0.0:3000").await
```

HTTP controllers use `#[routes]`, gRPC services use `#[grpc_routes]`. Both draw from the same bean graph (`Arc<BeanContext>`) — the same dependency injection graph.

## gRPC Reflection

Enable server reflection for introspection tools like `grpcurl` and gRPC UI. Reflection needs the encoded `FileDescriptorSet` of your protos — `r2e_grpc_build::compile()` already emits it, and `include_protos!()` already exposes it as `proto::FILE_DESCRIPTOR_SET`. Two pieces remain — declare the set on the service and enable reflection on the plugin:

```rust
#[grpc_routes(proto::greeter::greeter_server::Greeter, descriptor = proto::FILE_DESCRIPTOR_SET)]
impl GreeterService { /* ... */ }

AppBuilder::new()
    .plugin(GrpcServer::on_port("0.0.0.0:50051").with_reflection())
```

Each `register_grpc_service` contributes its service's descriptor set to the reflection registry (identical sets are stored once). For descriptor sets not carried by a service, use `with_reflection_descriptor(bytes)` — it also implies `with_reflection()`. Both reflection protocol versions (v1 and v1alpha) are served, on both transports (separate port and multiplexed).

This requires the `reflection` feature on `r2e-grpc` (`grpc-reflection` on the `r2e` facade) — without it, `with_reflection()` does not exist and the build fails instead of silently serving no reflection:

```toml
[dependencies]
r2e = { version = "0.3", features = ["grpc", "grpc-reflection"] }
```

With reflection enabled, clients can discover services without the proto file:

```bash
grpcurl -plaintext localhost:50051 list
grpcurl -plaintext localhost:50051 describe greeter.Greeter
```

## Configuration

The gRPC port can be configured via `application.yaml`:

```yaml
grpc:
  port: 50051
```

And referenced in the setup:

```rust
let config = R2eConfig::load().unwrap();
let grpc_port = config.get_or("grpc.port", "50051".to_string());
let grpc_addr = format!("0.0.0.0:{grpc_port}");

AppBuilder::new()
    .plugin(GrpcServer::on_port(grpc_addr))
```

## Prerequisites

- Struct-level `#[inject(identity)]` / `#[inject(request)]` fields are extracted per call from the call head (like an HTTP controller); a required struct identity authenticates every method. A service mixing public and protected methods uses `Option<I>` (field or parameter) — `#[anonymous]` is not available on gRPC
- The `GrpcServer` plugin must be installed before `build_state()`
- Proto files are compiled at build time — changes to `.proto` files require a `cargo build`

## CLI Scaffolding

`r2e add grpc` sets up gRPC in an existing project: enables the
`grpc`/`grpc-reflection` features on the `r2e` dependency, adds the
`tonic`/`tonic-prost`/`prost` dependencies and the `r2e-grpc-build`
build-dependency, and drops the one-line `build.rs`, a sample
`proto/greeter.proto`, and a `src/grpc/` module (`mod.rs` holds the single
shared `proto` module; one file per service reaches it via `super::proto`)
— the samples only if the project has no protos yet. `r2e new --grpc`
scaffolds the same, pre-wired into `App::build`.

For additional services:

```bash
r2e generate grpc-service User --package myapp
```

This creates:
- `proto/user.proto` — proto file with CRUD RPC definitions
- `src/grpc/user.rs` — Rust service implementation skeleton

The `--package` flag sets the protobuf package name (defaults to `myapp`).

After generation, you need to:
1. Register in `src/app.rs`: `.register_grpc_service::<UserService>()`
2. Run `cargo build` — build.rs picks up the new proto automatically

## Testing

`TestApp` reaches the registered services without a socket: enable the `grpc`
feature of `r2e-test` and pass `app.grpc()` to the generated client.

```rust
#[r2e::test(app = my_app::MyApp)]
async fn greets(app: TestApp) {
    let mut client = GreeterClient::new(app.grpc().as_user("alice", &["admin"]));
    let reply = client.say_hello(HelloRequest { name: "Bob".into() }).await.unwrap();
    assert_eq!(reply.into_inner().message, "Hello Bob!");
}
```

It works in both transport modes and covers streaming and reflection. See
[Testing § Calling gRPC services](./12-testing.md#calling-grpc-services).

## GrpcServer API Reference

| Constructor | Description |
|-------------|-------------|
| `GrpcServer::on_port(addr)` | gRPC on a separate port |
| `GrpcServer::multiplexed()` | gRPC and HTTP on the same port |
| `.with_grpc_web()` / `.with_grpc_web_cors(cors)` | grpc-web (tonic-web) on the multiplexed port, feature `grpc-web` |

| Method | Description |
|--------|-------------|
| `.with_reflection()` | Enable gRPC server reflection, v1 + v1alpha (requires the `reflection` feature) |
| `.with_reflection_descriptor(bytes)` | Enable reflection and register an extra encoded `FileDescriptorSet` |

| Builder Method | Description |
|----------------|-------------|
| `.register_grpc_service::<S>()` | Register a gRPC service (analog of `register_controller`) |
| `#[module(grpc_services(S))]` | A feature module owns the service — registered by `build_state()`, may inject the module's private beans |

## Supported Decorators

| Decorator | Description |
|-----------|-------------|
| `#[intercept(...)]` | Interceptors (impl and method level) |
| `#[roles(...)]` / `#[all_roles(...)]` | Role guards (impl and method level); the service needs a struct-level identity or the method an `#[inject(identity)]` parameter |
| `#[guard(...)]` | Any HTTP `Guard<I>` (impl and method level), built through `DecoratorSpec` |
| `#[inject(identity)]` | Identity — struct field or method parameter (`AuthenticatedUser` or `Option<AuthenticatedUser>`), extracted through the HTTP `FromRequestPartsVia` contract from the `authorization: Bearer ..` metadata |
| `#[inject(request)]` | Request-scoped struct field (any `FromRequestParts` type: `HeaderMap`, `Uri`, `ConnectInfo<SocketAddr>`, …); an HTTP-only extractor (`Query<T>`, `Path<T>`) compiles; whether it succeeds depends on the head and the target type (empty query string, tonic's `{*rest}` capture), and a rejection is a `Status`, never a panic |
| `#[request_helper]` | Helper (sync or `async`) on the façade, callable from methods through `self` |

Identity and guard rejections are projected onto `tonic::Status` by kind
(`r2e_grpc::rejection_to_status`). A method may also return
`Result<tonic::Response<T>, E>` with `E` an `HttpError`, a `Rejection`, any
`r2e_grpc::IntoStatus` type or a `#[derive(ApiError)]` enum: the generated
tonic method projects the error through the same table, with the message the
HTTP body would show — so a service's `Result<T, AppError>` is returned as is
by both the HTTP route and the gRPC method. Not supported: `#[pre_guard]`,
`#[anonymous]`, `Self` in a method signature. Migrating from the pre-0.10 identity trait:
`docs/migration/grpc-identity.md`.

## Validation Criteria

Launch the application and test the gRPC service:

```bash
grpcurl -plaintext -d '{"name":"World"}' localhost:50051 greeter.Greeter/SayHello
# → {"message":"Hello World!"}
```
