//! Async networking and OS shutdown signal helpers.

/// The async TCP listener, re-exported.
///
/// Not wrapped: axum's `serve` takes this concrete type, so a newtype would be
/// unwrapped at every call site and buy nothing. Naming it `rt::TcpListener`
/// still keeps `tokio::net` out of the rest of the workspace — a runtime swap
/// rewrites this line and the two constructors below ([`bind_tcp`],
/// `TcpListener::from_std`).
pub use tokio::net::TcpListener;

/// The async TCP client socket, re-exported.
///
/// Same reasoning as [`TcpListener`]: it is the concrete type every async TCP
/// API in the ecosystem speaks, so a newtype would be unwrapped at every call
/// site. Naming it `rt::TcpStream` keeps `tokio::net` out of the rest of the
/// workspace and out of examples/tests.
pub use tokio::net::TcpStream;

/// The async UDP socket, re-exported.
///
/// Same reasoning as [`TcpStream`]. Per-worker services (see
/// `r2e_core::runtime::worker`) adopt a pre-configured `std::net::UdpSocket`
/// (SO_REUSEPORT, buffer sizes, cBPF, …) with `UdpSocket::from_std`, which must
/// run inside the owning worker's runtime.
pub use tokio::net::UdpSocket;

/// Bind a TCP listener on `addr`.
///
/// The concrete listener type remains [`TcpListener`] because axum requires it
/// directly. The binding itself goes through this facade so the call site is
/// isolated.
pub async fn bind_tcp<A: tokio::net::ToSocketAddrs>(addr: A) -> std::io::Result<TcpListener> {
    TcpListener::bind(addr).await
}

/// Resolve `addr` to all its [`std::net::SocketAddr`] candidates using async DNS.
///
/// Returns every resolved address, in resolver order, so callers can try each
/// candidate like `tokio::net::TcpListener::bind` does (binding only the first
/// would silently drop the multi-address fallback — e.g. `localhost` resolving
/// to `::1` then `127.0.0.1`). Errors if resolution yields no address. This
/// goes through the facade (tokio's async resolver) so we never perform
/// blocking std DNS on an async thread.
pub async fn lookup_host(addr: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(addr).await?.collect();
    if addrs.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("could not resolve address: {addr}"),
        ));
    }
    Ok(addrs)
}

/// Future that resolves on Ctrl-C or SIGTERM (Unix).
///
/// This is the centralised shutdown-signal implementation extracted from
/// `builder.rs`. It logs the received signal before returning.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to listen for Ctrl-C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("Shutdown signal received, starting graceful shutdown");
}
