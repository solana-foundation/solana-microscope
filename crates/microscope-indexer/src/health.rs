use std::{
    env,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use axum::{extract::Request, http::StatusCode, routing::get, Router};

use crate::telemetry::{bind_addr, unix_now};

const PROBE_ADDR_VAR: &str = "MICROSCOPE_PROBE_ADDR";
const DEFAULT_PROBE_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 9091);

static STARTED: AtomicBool = AtomicBool::new(false);
static POLL_STALE_AFTER_SECONDS: AtomicU64 = AtomicU64::new(0);
static LAST_POLL_SUCCESS_UNIX: AtomicU64 = AtomicU64::new(0);
static STREAM_STALE_AFTER_SECONDS: AtomicU64 = AtomicU64::new(0);
static LAST_STREAM_PROBE_SUCCESS_UNIX: AtomicU64 = AtomicU64::new(0);

/// Gates readiness on RPC poll freshness. A threshold of 0 leaves readiness
/// blind to the poller, for deployments that do not run one.
pub fn expect_poll_heartbeat(stale_after_seconds: u64) {
    POLL_STALE_AFTER_SECONDS.store(stale_after_seconds, Ordering::Relaxed);
    LAST_POLL_SUCCESS_UNIX.store(unix_now(), Ordering::Relaxed);
}

pub fn record_poll_success() {
    LAST_POLL_SUCCESS_UNIX.store(unix_now(), Ordering::Relaxed);
}

/// Gates readiness on the Yellowstone endpoint answering an unary probe. Only
/// Yellowstone mode arms it, so RPC-only deployments never wait on it; a
/// threshold of 0 disables the check.
pub fn expect_stream_probe(stale_after_seconds: u64) {
    STREAM_STALE_AFTER_SECONDS.store(stale_after_seconds, Ordering::Relaxed);
    LAST_STREAM_PROBE_SUCCESS_UNIX.store(unix_now(), Ordering::Relaxed);
}

pub fn record_stream_probe_success() {
    LAST_STREAM_PROBE_SUCCESS_UNIX.store(unix_now(), Ordering::Relaxed);
}

pub fn mark_started() {
    STARTED.store(true, Ordering::Relaxed);
}

/// Binds before returning, so a port conflict stops the process instead of
/// leaving an indexer running with probe endpoints that never answer.
pub async fn serve() {
    let router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .fallback(|request: Request| async move {
            (
                StatusCode::NOT_FOUND,
                format!("{} is not a probe endpoint\n", request.uri().path()),
            )
        });

    let addr = bind_addr(
        PROBE_ADDR_VAR,
        env::var(PROBE_ADDR_VAR).ok().as_deref(),
        DEFAULT_PROBE_ADDR,
    )
    .unwrap_or_else(|message| panic!("{message}"));

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .unwrap_or_else(|err| panic!("failed to bind the probe address {addr}: {err}"));

    tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .unwrap_or_else(|err| panic!("the probe listener stopped: {err}"));
    });
}

async fn readyz() -> (StatusCode, String) {
    match evaluate(
        STARTED.load(Ordering::Relaxed),
        Heartbeat {
            stale_after_seconds: POLL_STALE_AFTER_SECONDS.load(Ordering::Relaxed),
            last_unix: LAST_POLL_SUCCESS_UNIX.load(Ordering::Relaxed),
        },
        Heartbeat {
            stale_after_seconds: STREAM_STALE_AFTER_SECONDS.load(Ordering::Relaxed),
            last_unix: LAST_STREAM_PROBE_SUCCESS_UNIX.load(Ordering::Relaxed),
        },
        unix_now(),
    ) {
        Ok(()) => (StatusCode::OK, "ok\n".to_string()),
        Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, format!("{reason}\n")),
    }
}

#[derive(Clone, Copy)]
struct Heartbeat {
    stale_after_seconds: u64,
    last_unix: u64,
}

impl Heartbeat {
    fn check(self, now_unix: u64, subject: &str) -> Result<(), String> {
        if self.stale_after_seconds == 0 {
            return Ok(());
        }
        let age = now_unix.saturating_sub(self.last_unix);
        if age > self.stale_after_seconds {
            return Err(format!(
                "{subject} in {age}s, over the {}s threshold",
                self.stale_after_seconds
            ));
        }
        Ok(())
    }
}

fn evaluate(
    started: bool,
    poll: Heartbeat,
    stream: Heartbeat,
    now_unix: u64,
) -> Result<(), String> {
    if !started {
        return Err("the indexer has not finished starting".to_string());
    }
    poll.check(now_unix, "no RPC poll has succeeded")?;
    stream.check(now_unix, "no Yellowstone endpoint probe has succeeded")
}

#[cfg(test)]
mod tests;
