use std::sync::OnceLock;
use std::time::{Duration, Instant};

use testcontainers::bollard::models::ContainerSummaryStateEnum;
use testcontainers::bollard::query_parameters::{
    ListContainersOptionsBuilder, RemoveContainerOptionsBuilder,
};
use testcontainers::core::client::{docker_client_instance, ClientError};
use testcontainers::core::error::TestcontainersError;
use testcontainers::core::ContainerRequest;
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, Image, ImageExt};

pub(crate) const MANAGED_LABEL: &str = "dev.r2e.devservices.managed";
pub(crate) const SCOPE_LABEL: &str = "dev.r2e.devservices.scope";
const SERVICE_LABEL: &str = "dev.r2e.devservices.service";
const CONFIG_LABEL: &str = "dev.r2e.devservices.config";
const MODE_LABEL: &str = "dev.r2e.devservices.mode";

/// Disable Ryuk and automatic garbage collection for post-mortem inspection.
pub(crate) const KEEP_ENV: &str = "R2E_DEVSERVICES_KEEP";

/// How long a container may sit in Docker's `created` state before [`cleanup`]
/// treats it as a leftover rather than a peer's start in progress.
const STARTING_GRACE_SECS: i64 = 120;

/// Stable identity attached to a cross-process shared container.
pub(crate) struct SharedIdentity {
    service: String,
    name: String,
    fingerprint: String,
}

impl SharedIdentity {
    /// Build an identity from every input that affects the service configuration.
    pub(crate) fn new(service: &str, configuration: &str) -> Self {
        let fingerprint = fingerprint(configuration);
        let name = format!(
            "r2e-devservices-{}-{service}-{fingerprint}",
            session_scope()
        );
        Self {
            service: service.to_string(),
            name,
            fingerprint,
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Add the labels used for reuse matching, Ryuk, and fallback cleanup.
    pub(crate) fn label<I: Image>(&self, request: ContainerRequest<I>) -> ContainerRequest<I> {
        managed_labels(request, &self.service, &self.fingerprint, "shared")
    }
}

/// Label an isolated container so Ryuk can reap it after an abnormal exit.
pub(crate) fn label_isolated<I: Image>(
    request: ContainerRequest<I>,
    service: &str,
    configuration: &str,
) -> ContainerRequest<I> {
    managed_labels(request, service, &fingerprint(configuration), "isolated")
}

fn managed_labels<I: Image>(
    request: ContainerRequest<I>,
    service: &str,
    configuration: &str,
    mode: &'static str,
) -> ContainerRequest<I> {
    request
        .with_label(MANAGED_LABEL, "true")
        .with_label(SCOPE_LABEL, session_scope())
        .with_label(SERVICE_LABEL, service)
        .with_label(CONFIG_LABEL, configuration)
        .with_label(MODE_LABEL, mode)
}

/// Stable session shared by every test binary launched from the same workspace.
pub(crate) fn session_scope() -> &'static str {
    static SCOPE: OnceLock<String> = OnceLock::new();
    SCOPE.get_or_init(|| {
        let source = std::env::var("R2E_DEVSERVICES_SESSION").unwrap_or_else(|_| {
            std::env::current_dir()
                .ok()
                .and_then(|path| path.canonicalize().ok().or(Some(path)))
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "r2e-default".to_string())
        });
        fingerprint(&source)
    })
}

pub(crate) fn keep_enabled() -> bool {
    truthy_env(KEEP_ENV)
}

pub(crate) fn truthy_env(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Start a container and recover from concurrent creators losing Docker's name race.
pub(crate) async fn start_with_retry<I, F>(what: &str, make: F) -> ContainerAsync<I>
where
    I: Image,
    F: Fn() -> ContainerRequest<I>,
{
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match make().start().await {
            Ok(container) => return container,
            Err(error) if is_contention(&error) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(error) => {
                panic!("failed to start the {what} dev service — is Docker running?: {error}")
            }
        }
    }
}

/// Is this failure another process racing us on the same shared container?
///
/// Two shapes, both transient: Docker refusing the duplicate name (409 on
/// create), and the container we just created disappearing under us because a
/// peer's [`cleanup`] reclaimed it — which surfaces from the readiness wait,
/// not from create, hence the message match.
fn is_contention(error: &TestcontainersError) -> bool {
    if matches!(
        error,
        TestcontainersError::Client(ClientError::CreateContainer(
            testcontainers::bollard::errors::Error::DockerResponseServerError {
                status_code: 409,
                ..
            }
        ))
    ) {
        return true;
    }
    let message = error.to_string();
    message.contains("dead or marked for removal") || message.contains("No such container")
}

/// Fallback cleanup for resources left behind before Ryuk was available.
///
/// Ryuk is the primary lifecycle owner. This only removes stopped containers,
/// same-scope duplicates, and containers created by the pre-Ryuk implementation.
pub(crate) async fn cleanup(identity: &SharedIdentity) {
    if keep_enabled() {
        return;
    }

    let Ok(docker) = docker_client_instance().await else {
        return;
    };
    let filters = std::collections::HashMap::from([(
        "label".to_string(),
        vec![
            format!("{MANAGED_LABEL}=true"),
            format!("{SERVICE_LABEL}={}", identity.service.as_str()),
        ],
    )]);
    let options = ListContainersOptionsBuilder::new()
        .all(true)
        .filters(&filters)
        .build();
    let Ok(containers) = docker.list_containers(Some(options)).await else {
        return;
    };

    let remove_options = RemoveContainerOptionsBuilder::new().force(true).build();
    for container in containers {
        let Some(id) = container.id.as_deref() else {
            continue;
        };
        let labels = container.labels.as_ref();
        let container_scope = labels.and_then(|labels| labels.get(SCOPE_LABEL));
        let same_scope = container_scope.is_some_and(|value| value == session_scope());
        let legacy = container_scope.is_none();
        let same_configuration = labels
            .and_then(|labels| labels.get(CONFIG_LABEL))
            .is_some_and(|value| value == &identity.fingerprint);
        let current_name = container.names.as_ref().is_some_and(|names| {
            names
                .iter()
                .any(|name| name.trim_start_matches('/') == identity.name)
        });
        // A container is worth keeping only while it is serving or on its way
        // there: running, restarting, or freshly `created` — that last one
        // belongs to a peer process racing us on the same shared container, and
        // removing it would break *its* start, not ours. Everything else
        // (exited, dead, paused, removing, an unreported state, a `created`
        // nobody has started within the grace period) is a leftover we reclaim.
        let starting = matches!(container.state, Some(ContainerSummaryStateEnum::CREATED))
            && container
                .created
                .is_some_and(|created| unix_now().saturating_sub(created) <= STARTING_GRACE_SECS);
        let live = starting
            || matches!(
                container.state,
                Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING)
            );

        if !live || legacy || (same_scope && same_configuration && !current_name) {
            let _ = docker
                .remove_container(id, Some(remove_options.clone()))
                .await;
        }
    }
}

/// Wait until the published service port serves connections.
///
/// A plain connect is not enough: Docker's port proxy binds the host port as
/// soon as the container starts, so it accepts — then hangs up — while the
/// service inside is still booting (Postgres' `initdb` phase, for one). The
/// probe therefore holds the connection briefly: a service that is up leaves
/// it open waiting for a client request, the proxy's stand-in closes it.
///
/// This is what makes a *reused* container safe to hand out — testcontainers
/// applies no wait strategy on reuse, it returns the running container as is.
pub(crate) async fn wait_tcp_ready(host: &str, port: u16, what: &str) {
    let host = host.to_string();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let probe_host = host.clone();
        #[expect(
            clippy::disallowed_methods,
            reason = "r2e-devservices has no r2e-core dependency; this blocking probe is runtime-neutral test plumbing"
        )]
        let reachable = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            use std::net::{TcpStream, ToSocketAddrs};

            (probe_host.as_str(), port)
                .to_socket_addrs()
                .ok()
                .into_iter()
                .flatten()
                .any(|address| {
                    let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_secs(2))
                    else {
                        return false;
                    };
                    if stream
                        .set_read_timeout(Some(Duration::from_millis(250)))
                        .is_err()
                    {
                        return false;
                    }
                    let mut probe = [0_u8; 1];
                    match (&stream).read(&mut probe) {
                        // Hung up on us: nothing is listening behind the proxy.
                        Ok(0) => false,
                        // A banner (Redis sends none, but some services do).
                        Ok(_) => true,
                        // Silence: the service is up and waiting for a request.
                        Err(error) => matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ),
                    }
                })
        })
        .await
        .unwrap_or(false);

        if reachable {
            return;
        }
        if Instant::now() >= deadline {
            panic!("{what} dev service did not become reachable at {host}:{port} within 60s");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Wall-clock seconds since the epoch, matching Docker's `created` field.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn fingerprint(value: &str) -> String {
    format!("{:016x}", fnv1a(FNV_OFFSET, value.as_bytes()))
}

/// Send an HTTP request with a 10s timeout, asserting a 2xx response and
/// returning the body text. Shared by HTTP-managed dev services (`openfga`,
/// `keycloak`).
#[cfg(any(feature = "openfga", feature = "keycloak"))]
pub(crate) async fn send_checked_post(
    what: &str,
    url: &str,
    request: reqwest::RequestBuilder,
) -> String {
    let response = request
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{what} to {url} failed: {e}"));
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        panic!("{what} to {url} returned {status}: {text}");
    }
    text
}

/// The FNV-1a starting state, exposed so a digest can be folded in several
/// chunks (see `service::digest`).
pub(crate) const FNV_OFFSET: u64 = 0xcbf29ce484222325;

pub(crate) fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
