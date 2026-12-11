//! Health checks and Prometheus metrics for operators. Everything here is an aggregate: nothing
//! says which client did what.

use std::fmt::Write;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::json;

use crate::api::AppState;

/// When the server started, in Unix seconds.
static STARTED: OnceLock<f64> = OnceLock::new();

/// Note the start time for `electuary_start_time_seconds`.
pub fn mark_start() {
    STARTED.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs() as f64)
    });
}

/// How recently the node must have answered for the server to count as healthy.
const STALE_AFTER: Duration = Duration::from_secs(30);

/// `GET /health`: 200 while the server follows its node, 503 otherwise.
pub async fn health(State(s): State<AppState>) -> Response {
    let idx = s.index.read().unwrap();
    let since = idx.last_poll.map(|t| t.elapsed());
    let healthy = idx.tip().is_some() && since.is_some_and(|d| d < STALE_AFTER);
    let body = json!({
        "healthy": healthy,
        "network": idx.network.name(),
        "height": idx.tip(),
        "seconds_since_node_poll": since.map(|d| d.as_secs()),
        "version": env!("CARGO_PKG_VERSION"),
    });
    let status = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(body),
    )
        .into_response()
}

async fn metrics(State(s): State<AppState>) -> Response {
    let mut out = String::new();
    let mut put = |name: &str, kind: &str, help: &str, lines: &[(String, f64)]| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (labels, v) in lines {
            let _ = writeln!(out, "{name}{labels} {v}");
        }
    };
    let one = |v: f64| [(String::new(), v)];
    if let Some(started) = STARTED.get() {
        put(
            "electuary_start_time_seconds",
            "gauge",
            "When the server started, in Unix seconds.",
            &one(*started),
        );
    }
    {
        let idx = s.index.read().unwrap();
        put(
            "electuary_tip_height",
            "gauge",
            "Height of the indexed tip.",
            &one(idx.tip().map_or(-1.0, |h| h as f64)),
        );
        put(
            "electuary_mempool_transactions",
            "gauge",
            "Unconfirmed transactions in the batches being served.",
            &one(idx.mempool.len() as f64),
        );
        put(
            "electuary_mempool_batches",
            "gauge",
            "Mempool batches being served.",
            &one(idx.batches.len() as f64),
        );
        put(
            "electuary_fee_rate",
            "gauge",
            "Fee estimates in grains per byte.",
            &[
                ("{level=\"minimum\"}".into(), idx.fees.minimum as f64),
                ("{level=\"normal\"}".into(), idx.fees.normal as f64),
                ("{level=\"priority\"}".into(), idx.fees.priority as f64),
            ],
        );
        put(
            "electuary_node_poll_age_seconds",
            "gauge",
            "Seconds since the node last answered a full poll.",
            &one(idx.last_poll.map_or(-1.0, |t| t.elapsed().as_secs_f64())),
        );
        put(
            "electuary_node_errors_total",
            "counter",
            "Node polls that failed.",
            &one(idx.node_errors as f64),
        );
    }
    let l = &s.limits;
    put(
        "electuary_streams_open",
        "gauge",
        "Live-stream connections open now.",
        &one(l.streams() as f64),
    );
    put(
        "electuary_streams_max",
        "gauge",
        "Most live-stream connections allowed at once (--max-streams).",
        &one(l.max_streams() as f64),
    );
    let served = |i: usize| l.served[i].load(Ordering::Relaxed) as f64;
    put(
        "electuary_requests_total",
        "counter",
        "Requests served, by kind.",
        &[
            ("{kind=\"general\"}".into(), served(0)),
            ("{kind=\"blocks\"}".into(), served(1)),
            ("{kind=\"submit\"}".into(), served(2)),
        ],
    );
    put(
        "electuary_requests_refused_total",
        "counter",
        "Requests and streams refused for going over a limit.",
        &one(l.refused.load(Ordering::Relaxed) as f64),
    );
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        out,
    )
        .into_response()
}

/// The metrics endpoint, served on its own address so it never faces the internet by accident.
pub fn metrics_router(state: AppState) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .route("/health", get(health))
        .with_state(state)
}
