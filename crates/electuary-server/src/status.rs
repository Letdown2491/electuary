//! `electuary status`: a running server's health and counters, read from its own endpoints, for
//! operators who don't run Prometheus.

/// `println!`, but stop quietly when standard output is closed, as when piped into `head`.
macro_rules! out {
    () => { out!("") };
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        if writeln!(std::io::stdout(), $($arg)*).is_err() {
            std::process::exit(0);
        }
    }};
}

use std::collections::HashMap;
use std::time::Duration;

use serde_json::Value;

/// Print the status of the server listening on `listen` (and on `metrics`, if given). Returns the
/// process exit code: 0 when the server is healthy, 1 when it isn't or can't be reached.
pub async fn run(listen: &str, metrics: Option<&str>) -> i32 {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    // The metrics address serves /health too, so one address is enough when metrics are on.
    let main = metrics.unwrap_or(listen);
    let health = match get(&client, main, "/health").await {
        Ok(body) => match serde_json::from_str::<Value>(&body) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {main} answered /health with something unexpected: {e}");
                return 1;
            }
        },
        Err(e) => {
            eprintln!("error: no server answering on {main}: {e}");
            return 1;
        }
    };
    let healthy = health["healthy"].as_bool() == Some(true);
    out!(
        "electuary {}, {}: {}",
        health["version"].as_str().unwrap_or("?"),
        health["network"].as_str().unwrap_or("?"),
        match (healthy, health["seconds_since_node_poll"].as_u64()) {
            (true, _) => "healthy".to_string(),
            // The first full poll comes once the server has caught up with its node.
            (false, None) => {
                "starting: not caught up with its node yet. That takes a few minutes the first time; if it stays like this, the server's log says why".to_string()
            }
            (false, Some(s)) => format!("NOT HEALTHY: its node hasn't answered for {s} s"),
        }
    );
    let tip = health["height"]
        .as_u64()
        .map_or("none yet".to_string(), |h| format!("block {h}"));
    let poll = health["seconds_since_node_poll"]
        .as_u64()
        .map_or("never".to_string(), |s| format!("{s} s ago"));
    row("tip", &format!("{tip}, node last answered {poll}"));

    let Some(addr) = metrics else {
        out!("\nCounters are on the metrics address: pass --metrics-listen, as the server was started with.");
        return i32::from(!healthy);
    };
    let m = match get(&client, addr, "/metrics").await {
        Ok(body) => parse_metrics(&body),
        Err(e) => {
            eprintln!("error: can't read metrics from {addr}: {e}");
            return 1;
        }
    };
    let v = |key: &str| m.get(key).copied().unwrap_or(0.0) as u64;
    if let Some(started) = m.get("electuary_start_time_seconds") {
        let up = now_secs().saturating_sub(*started as u64);
        row("up", &duration(up));
    }
    row(
        "mempool",
        &format!(
            "{} in {}",
            count(v("electuary_mempool_transactions"), "transaction"),
            count(v("electuary_mempool_batches"), "batch")
        ),
    );
    row(
        "fees",
        &format!(
            "{} / {} / {} grains per byte (minimum / normal / priority)",
            v("electuary_fee_rate{level=\"minimum\"}"),
            v("electuary_fee_rate{level=\"normal\"}"),
            v("electuary_fee_rate{level=\"priority\"}")
        ),
    );
    row(
        "streams",
        &format!(
            "{} open of {} allowed",
            grouped(v("electuary_streams_open")),
            grouped(v("electuary_streams_max"))
        ),
    );
    let general = v("electuary_requests_total{kind=\"general\"}");
    let blocks = v("electuary_requests_total{kind=\"blocks\"}");
    let submit = v("electuary_requests_total{kind=\"submit\"}");
    row(
        "requests",
        &format!(
            "{} served (chain data {}, blocks {}, submissions {}), {} refused for limits",
            grouped(general + blocks + submit),
            grouped(general),
            grouped(blocks),
            grouped(submit),
            grouped(v("electuary_requests_refused_total"))
        ),
    );
    row(
        "node errors",
        &grouped(v("electuary_node_errors_total")).to_string(),
    );
    out!("\nRequest and error counts are totals since the server started.");
    i32::from(!healthy)
}

async fn get(client: &reqwest::Client, addr: &str, path: &str) -> Result<String, String> {
    let url = format!("http://{}{path}", connectable(addr));
    let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
    // /health answers 503 with its usual body when the server is unhealthy.
    resp.text().await.map_err(|e| e.to_string())
}

/// A listen address as something to connect to: a wildcard address means this machine.
fn connectable(addr: &str) -> String {
    if let Some(port) = addr.strip_prefix("0.0.0.0:") {
        format!("127.0.0.1:{port}")
    } else if let Some(port) = addr.strip_prefix("[::]:") {
        format!("[::1]:{port}")
    } else {
        addr.to_string()
    }
}

/// Prometheus text format: `name{labels} value` per line, keyed by everything before the value.
fn parse_metrics(body: &str) -> HashMap<String, f64> {
    body.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let (key, value) = l.rsplit_once(' ')?;
            Some((key.to_string(), value.parse().ok()?))
        })
        .collect()
}

fn row(label: &str, value: &str) {
    out!("  {:<12} {value}", format!("{label}:"));
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

/// "1 batch", "2 batches", "1,000 transactions".
fn count(n: u64, one: &str) -> String {
    let many = if one.ends_with('h') {
        format!("{one}es")
    } else {
        format!("{one}s")
    };
    format!("{} {}", grouped(n), if n == 1 { one } else { &many })
}

/// 1234567 as "1,234,567".
fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_parse_and_numbers_read_well() {
        let m = parse_metrics(
            "# HELP x y\n# TYPE x gauge\nelectuary_tip_height 2100\nelectuary_fee_rate{level=\"normal\"} 3\n",
        );
        assert_eq!(m["electuary_tip_height"], 2100.0);
        assert_eq!(m["electuary_fee_rate{level=\"normal\"}"], 3.0);
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(count(1, "batch"), "1 batch");
        assert_eq!(count(2, "batch"), "2 batches");
        assert_eq!(count(1_000, "transaction"), "1,000 transactions");
        assert_eq!(duration(59), "0 min");
        assert_eq!(duration(3_700), "1 h 1 min");
        assert_eq!(duration(90_000), "1 d 1 h");
        assert_eq!(connectable("0.0.0.0:8750"), "127.0.0.1:8750");
        assert_eq!(connectable("[::]:8750"), "[::1]:8750");
        assert_eq!(connectable("127.0.0.1:9750"), "127.0.0.1:9750");
    }
}
