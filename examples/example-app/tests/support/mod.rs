//! Helpers shared by the serve-path targets (`serve`, `serve_prometheus_disabled`,
//! `serve_observability`, `serve_observability_disabled`). Not a target itself
//! (no `main.rs`): each target pulls it in with
//! `#[path = "../support/mod.rs"] mod support;`.
//!
//! The point of these targets is the **real** serve path — `build_state()` →
//! `prepare()` → `run_with_listener()` on a bound TCP socket — not an
//! in-process `Router::oneshot` nor `TestApp` (which skips the plugin serve
//! hooks). Requests therefore go over the wire with a minimal HTTP/1.1 client.

#![allow(dead_code)] // each target uses a subset of these helpers

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use r2e::prelude::*;
use r2e::rt::io::{AsyncReadExt, AsyncWriteExt};

/// A plain controller giving every served app one known route.
#[controller(path = "/api")]
pub struct PingController;

#[routes]
impl PingController {
    #[get("/ping")]
    async fn ping(&self) -> &'static str {
        "pong"
    }
}

/// An app served for real on an ephemeral port.
pub struct Served {
    addr: SocketAddr,
    stop: StopHandle,
    server: r2e::rt::JobHandle<Result<(), String>>,
}

impl Served {
    /// Bind `127.0.0.1:0`, then `prepare()` + `run_with_listener()` the app on
    /// a spawned task. The listener is bound before `run` starts, so requests
    /// sent right away queue in the backlog instead of racing the server.
    pub async fn start<T: Clone + Send + Sync + 'static>(app: AppBuilder<T>) -> Self {
        let listener = r2e::rt::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let prepared = app.prepare(&addr.to_string());
        let stop = prepared.stop_handle();
        let server = r2e::rt::spawn(async move {
            prepared
                .run_with_listener(listener)
                .await
                .map_err(|e| e.to_string())
        });
        Self { addr, stop, server }
    }

    pub async fn get(&self, path: &str) -> WireResponse {
        self.request("GET", path, &[], None).await
    }

    pub async fn get_with(&self, path: &str, headers: &[(&str, &str)]) -> WireResponse {
        self.request("GET", path, headers, None).await
    }

    /// One HTTP/1.1 request on a fresh connection (`Connection: close`).
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> WireResponse {
        let mut stream = r2e::rt::timeout(
            Duration::from_secs(5),
            r2e::rt::TcpStream::connect(self.addr),
        )
        .await
        .expect("connect timed out")
        .expect("connect failed");

        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            self.addr
        );
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if let Some(body) = body {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");

        stream.write_all(head.as_bytes()).await.unwrap();
        if let Some(body) = body {
            stream.write_all(body).await.unwrap();
        }

        let mut raw = Vec::new();
        r2e::rt::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
            .await
            .expect("response timed out")
            .expect("read failed");
        WireResponse::parse(&raw)
    }

    /// Programmatic graceful stop; asserts `run()` returned cleanly.
    pub async fn stop(self) {
        self.stop.stop();
        let result = r2e::rt::timeout(Duration::from_secs(10), self.server)
            .await
            .expect("server did not stop within 10s after StopHandle::stop()")
            .expect("server task panicked");
        assert!(result.is_ok(), "run() returned an error: {result:?}");
    }
}

/// A parsed HTTP/1.1 response (status, lower-cased headers, de-chunked body).
#[derive(Debug)]
pub struct WireResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl WireResponse {
    fn parse(raw: &[u8]) -> Self {
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("no header terminator in: {:?}", String::from_utf8_lossy(raw)));
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap();
        let status = status_line
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("bad status line: {status_line}"));
        let headers: HashMap<String, String> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect();
        let rest = &raw[split + 4..];
        let body = if headers
            .get("transfer-encoding")
            .is_some_and(|te| te.eq_ignore_ascii_case("chunked"))
        {
            dechunk(rest)
        } else {
            rest.to_vec()
        };
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> serde_json::Value {
        r2e::json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("body is not JSON ({e}): {}", self.text()))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = data.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size_line = String::from_utf8_lossy(&data[..eol]);
        let size = usize::from_str_radix(size_line.split(';').next().unwrap().trim(), 16)
            .unwrap_or(0);
        if size == 0 {
            return out;
        }
        let start = eol + 2;
        out.extend_from_slice(&data[start..start + size]);
        data = &data[start + size + 2..];
    }
}

/// Poll `cond` every 10ms until it holds or `within` elapses.
pub async fn eventually(within: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + within;
    loop {
        if cond() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        r2e::rt::sleep(Duration::from_millis(10)).await;
    }
}
