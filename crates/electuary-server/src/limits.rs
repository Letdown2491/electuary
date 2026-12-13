//! Rate limits and connection caps, so one client can't crowd out the rest.
//!
//! Clients are told apart by IP address (IPv6 by /64), held only in memory for as long as their
//! limits need it and never logged. Behind a reverse proxy, `--trust-proxy` takes the address
//! from the proxy's `X-Forwarded-For` header instead.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// A token bucket: `burst` requests at once, refilled at `per_sec`.
#[derive(Clone, Copy, Debug)]
pub struct Rate {
    pub burst: f64,
    pub per_sec: f64,
}

/// What the server allows each client.
#[derive(Clone, Debug)]
pub struct Config {
    /// Read the client's address from `X-Forwarded-For`.
    pub trust_proxy: bool,
    /// Live streams at once, in total.
    pub max_streams: usize,
    /// Live streams at once, per client.
    pub max_streams_per_client: usize,
    /// Status, headers, filters, pages and mempool: cheap and cacheable.
    pub general: Rate,
    /// Block downloads, which each cost a call to the node.
    pub blocks: Rate,
    /// Transaction and fee-bump submissions.
    pub submit: Rate,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            trust_proxy: false,
            max_streams: 2_000,
            max_streams_per_client: 4,
            general: Rate {
                burst: 300.0,
                per_sec: 50.0,
            },
            blocks: Rate {
                burst: 500.0,
                per_sec: 50.0,
            },
            submit: Rate {
                burst: 10.0,
                per_sec: 0.2,
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    General,
    Blocks,
    Submit,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

/// A client: an IPv4 address, or the /64 an IPv6 address belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Client(u128);

impl Client {
    fn of(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self(u128::from(u32::from(v4))),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Self(u128::from(u32::from(v4))),
                None => Self(u128::from(v6) & !((1u128 << 64) - 1) | 1 << 32),
            },
        }
    }
}

/// Limits shared by every request.
pub struct Limits {
    config: Config,
    /// Requests refused for going over a limit, for metrics.
    pub refused: AtomicU64,
    /// Requests served, by kind: general, blocks, submissions. For metrics.
    pub served: [AtomicU64; 3],
    buckets: Mutex<HashMap<(Client, Kind), Bucket>>,
    streams: Mutex<HashMap<Client, usize>>,
    total_streams: AtomicUsize,
}

pub type SharedLimits = Arc<Limits>;

impl Limits {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            refused: AtomicU64::new(0),
            served: Default::default(),
            buckets: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            total_streams: AtomicUsize::new(0),
        }
    }

    fn rate(&self, kind: Kind) -> Rate {
        match kind {
            Kind::General => self.config.general,
            Kind::Blocks => self.config.blocks,
            Kind::Submit => self.config.submit,
        }
    }

    /// Live streams open now.
    pub fn streams(&self) -> usize {
        self.total_streams.load(Ordering::Relaxed)
    }

    /// Most live streams allowed at once.
    pub fn max_streams(&self) -> usize {
        self.config.max_streams
    }

    fn client(&self, peer: SocketAddr, headers: &HeaderMap) -> Client {
        if self.config.trust_proxy {
            // The proxy appends the address it saw, so the last entry is the one to trust.
            let forwarded = headers
                .get_all("x-forwarded-for")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .filter_map(|a| a.trim().parse::<IpAddr>().ok())
                .next_back();
            if let Some(ip) = forwarded {
                return Client::of(ip);
            }
        }
        Client::of(peer.ip())
    }

    /// Take one token, or say how long until one is free.
    fn take(&self, client: Client, kind: Kind) -> Result<(), Duration> {
        let rate = self.rate(kind);
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap();
        let b = buckets.entry((client, kind)).or_insert(Bucket {
            tokens: rate.burst,
            last: now,
        });
        b.tokens =
            (b.tokens + now.duration_since(b.last).as_secs_f64() * rate.per_sec).min(rate.burst);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - b.tokens) / rate.per_sec))
        }
    }

    /// Forget clients whose buckets have refilled, so memory doesn't grow without bound.
    pub fn prune(&self) {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap();
        buckets.retain(|(_, kind), b| {
            let rate = self.rate(*kind);
            b.tokens + now.duration_since(b.last).as_secs_f64() * rate.per_sec < rate.burst
        });
    }
}

/// A stream connection's place under the caps, given back when it's dropped.
pub struct StreamSlot {
    limits: SharedLimits,
    client: Client,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.limits.total_streams.fetch_sub(1, Ordering::Relaxed);
        let mut streams = self.limits.streams.lock().unwrap();
        if let Some(n) = streams.get_mut(&self.client) {
            *n -= 1;
            if *n == 0 {
                streams.remove(&self.client);
            }
        }
    }
}

/// Claim a stream slot for this request's client, or refuse.
pub fn stream_slot(
    limits: &SharedLimits,
    peer: SocketAddr,
    headers: &HeaderMap,
) -> Result<StreamSlot, Response> {
    let client = limits.client(peer, headers);
    let mut streams = limits.streams.lock().unwrap();
    if streams
        .get(&client)
        .is_some_and(|n| *n >= limits.config.max_streams_per_client)
    {
        limits.refused.fetch_add(1, Ordering::Relaxed);
        return Err(too_many(
            Duration::from_secs(30),
            "too many streams from this address",
        ));
    }
    if limits.total_streams.fetch_add(1, Ordering::Relaxed) >= limits.config.max_streams {
        limits.total_streams.fetch_sub(1, Ordering::Relaxed);
        limits.refused.fetch_add(1, Ordering::Relaxed);
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, HeaderValue::from_static("60"))],
            "this server has no room for more streams; try another",
        )
            .into_response());
    }
    // Only now, so that a refused client leaves nothing behind.
    *streams.entry(client).or_insert(0) += 1;
    Ok(StreamSlot {
        limits: limits.clone(),
        client,
    })
}

fn too_many(wait: Duration, msg: &'static str) -> Response {
    let secs = wait.as_secs().max(1).to_string();
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(
            header::RETRY_AFTER,
            HeaderValue::from_str(&secs).expect("digits"),
        )],
        msg,
    )
        .into_response()
}

/// Middleware: charge each request to its client's bucket. Streams are capped separately.
pub async fn rate_limit(
    State(limits): State<SharedLimits>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let kind = if req.method() == Method::POST {
        Kind::Submit
    } else if path.starts_with("/v1/block/") {
        Kind::Blocks
    } else {
        Kind::General
    };
    if path != "/v1/stream" {
        let client = limits.client(peer, req.headers());
        if let Err(wait) = limits.take(client, kind) {
            limits.refused.fetch_add(1, Ordering::Relaxed);
            return too_many(wait, "slow down");
        }
        limits.served[kind as usize].fetch_add(1, Ordering::Relaxed);
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_refuse_bursts_and_ipv6_groups_by_64() {
        let limits = Arc::new(Limits::new(Config {
            max_streams: 3,
            max_streams_per_client: 2,
            ..Config::default()
        }));
        let a = Client::of("10.0.0.1".parse().unwrap());
        for _ in 0..10 {
            assert!(limits.take(a, Kind::Submit).is_ok());
        }
        assert!(limits.take(a, Kind::Submit).is_err());
        assert!(limits.take(a, Kind::General).is_ok());
        assert!(limits
            .take(Client::of("10.0.0.2".parse().unwrap()), Kind::Submit)
            .is_ok());
        assert!(
            Client::of("2001:db8::1".parse().unwrap())
                == Client::of("2001:db8::ffff".parse().unwrap())
        );
        assert!(
            Client::of("2001:db8:0:1::1".parse().unwrap())
                != Client::of("2001:db8::1".parse().unwrap())
        );
        assert!(Client::of("::ffff:10.0.0.1".parse().unwrap()) == a);

        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let other: SocketAddr = "10.0.0.9:5000".parse().unwrap();
        let none = HeaderMap::new();
        let s1 = stream_slot(&limits, peer, &none).unwrap();
        let _s2 = stream_slot(&limits, peer, &none).unwrap();
        assert!(stream_slot(&limits, peer, &none).is_err(), "per-client cap");
        let _s3 = stream_slot(&limits, other, &none).unwrap();
        assert!(
            stream_slot(&limits, "10.0.0.8:1".parse().unwrap(), &none).is_err(),
            "total cap"
        );
        assert_eq!(
            limits.streams.lock().unwrap().len(),
            2,
            "nothing kept for those refused"
        );
        drop(s1);
        assert!(stream_slot(&limits, peer, &none).is_ok());
    }

    #[test]
    fn the_proxy_header_counts_only_when_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.2.3.4, 5.6.7.8".parse().unwrap());
        let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let trusting = Limits::new(Config {
            trust_proxy: true,
            ..Config::default()
        });
        let wary = Limits::new(Config::default());
        assert!(trusting.client(peer, &headers) == Client::of("5.6.7.8".parse().unwrap()));
        assert!(wary.client(peer, &headers) == Client::of(peer.ip()));
    }
}
