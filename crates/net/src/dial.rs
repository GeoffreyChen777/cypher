//! Happy-eyeballs WebSocket dialing (RFC 8305, simplified).
//!
//! `tokio_tungstenite::connect_async` tries resolved addresses SEQUENTIALLY
//! with no per-address bound, so a network that advertises IPv6 but blackholes
//! it (captive portals, airplane wifi) hangs the first SYN until the caller's
//! whole-dial timeout — and the retry repeats the identical order, so the
//! socket never comes up at all. Browsers (and this codebase's reqwest stack
//! via hyper-util) race address families and connect fine on the same network;
//! every WebSocket dial goes through here so they behave the same way:
//! resolve, interleave v6/v4, start one TCP attempt every [`STAGGER`] (or
//! immediately when the previous attempt fails), first connected stream wins
//! and the losers are dropped mid-flight.
//!
//! The winner also gets `TCP_NODELAY` — the protocols upstairs exchange
//! back-to-back small frames (join → eph-join, ack → push) that Nagle would
//! pointlessly pair with delayed ACKs.
//!
//! Proxies, for the same reason: reqwest honours `HTTPS_PROXY` / `HTTP_PROXY`
//! / `ALL_PROXY` and `NO_PROXY` from the environment, so a WebSocket dial reads
//! the same variables and tunnels through the proxy with HTTP `CONNECT`.
//! Otherwise, behind a network whose only way out is an HTTP proxy, every
//! HTTPS request would work while every socket failed, and the clients would
//! silently degrade to HTTP polling.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::{Error as WsError, UrlError};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Delay before starting the next address attempt while one is still pending
/// (RFC 8305 §5's "Connection Attempt Delay"; 250ms is its recommended value).
const STAGGER: Duration = Duration::from_millis(250);

/// Per-room WebSocket dial token bucket defaults (G1c, docs/design/do-cost.md):
/// allow a short burst of 12 dials per normalized room URL, then pace further
/// attempts to 1 per 10 seconds so a reconnect bug can never storm a Durable
/// Object. Delay-only (never fails a dial).
const DIAL_BURST: u32 = 12;
const DIAL_REFILL: Duration = Duration::from_secs(10);
/// Hard cap on tracked room buckets; stale full buckets are swept first so
/// memory stays bounded even across thousands of chats.
const DIAL_BUCKET_CAP: usize = 256;

/// Token bucket keyed by normalized room URL (`scheme://host:port/path`).
///
/// Tracks `full_at`, the instant at which the bucket will have refilled to full
/// capacity (`burst` tokens). A bucket with `full_at <= now` is full (zero
/// debt) and safe to evict; each dial adds `refill` to `full_at`, and must wait
/// only when `full_at` exceeds `now + burst * refill`.
pub(crate) struct DialLimiter {
    burst: u32,
    refill: Duration,
    max_buckets: usize,
    buckets: Mutex<HashMap<String, Instant>>,
}

impl DialLimiter {
    pub(crate) fn new(burst: u32, refill: Duration, max_buckets: usize) -> Self {
        Self {
            burst: burst.max(1),
            refill,
            max_buckets: max_buckets.max(1),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn take(&self, key: &str) -> Duration {
        self.take_at(key, Instant::now())
    }

    pub(crate) fn take_at(&self, key: &str, now: Instant) -> Duration {
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !buckets.contains_key(key) && buckets.len() >= self.max_buckets {
            buckets.retain(|_, full_at| *full_at > now);
            if buckets.len() >= self.max_buckets
                && let Some(oldest_key) = buckets
                    .iter()
                    .min_by_key(|(_, full_at)| *full_at)
                    .map(|(k, _)| k.clone())
            {
                buckets.remove(&oldest_key);
            }
        }
        let full_at = buckets.entry(key.to_owned()).or_insert(now);
        let base = (*full_at).max(now);
        let next = base + self.refill;
        *full_at = next;
        let window = self.refill.saturating_mul(self.burst);
        let limit = now + window;
        next.saturating_duration_since(limit)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

fn global_dial_limiter() -> &'static DialLimiter {
    static LIMITER: OnceLock<DialLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| DialLimiter::new(DIAL_BURST, DIAL_REFILL, DIAL_BUCKET_CAP))
}

/// Normalize a WebSocket URI to `scheme://host:port/path`, stripping query
/// parameters (rotating `?token=` / `?device=`) so every dial to the same
/// Durable Object room shares one token bucket.
fn room_key(uri: &tokio_tungstenite::tungstenite::http::Uri) -> Option<String> {
    let scheme = uri.scheme_str().unwrap_or("ws").to_ascii_lowercase();
    let host = uri
        .host()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = uri.port_u16().unwrap_or(match scheme.as_str() {
        "wss" => 443,
        _ => 80,
    });
    let path = uri.path();
    if host.contains(':') {
        Some(format!("{scheme}://[{host}]:{port}{path}"))
    } else {
        Some(format!("{scheme}://{host}:{port}{path}"))
    }
}

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Dial `url` (ws/wss) with happy-eyeballs TCP racing, then run TLS + the
/// WebSocket handshake on the winning stream. A success also broadcasts
/// [`crate::wake::notify_online`] so sibling sockets waiting out a reconnect
/// backoff redial immediately instead of sleeping through the recovery.
pub async fn connect_ws(url: &str) -> Result<WsStream, WsError> {
    let request = url.into_client_request()?;
    connect_request(request).await
}

pub async fn connect_request(
    mut request: tokio_tungstenite::tungstenite::http::Request<()>,
) -> Result<WsStream, WsError> {
    lift_bearer(&mut request)?;
    let uri = request.uri();
    let host = uri
        .host()
        .ok_or(WsError::Url(UrlError::NoHostName))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("wss") => 443,
        _ => 80,
    });
    // Per-room dial storm guard (G1c): pace rapid reconnect loops to the same
    // remote room URL without ever failing a dial. Loopback hosts stay
    // unthrottled (like `proxy_for`) so local dev/test bursts aren't slowed.
    if !is_loopback(&host)
        && let Some(key) = room_key(uri)
    {
        let wait = global_dial_limiter().take(&key);
        if !wait.is_zero() {
            tracing::debug!(
                room = %key,
                wait_ms = wait.as_millis() as u64,
                "WebSocket dial rate-limited; pacing reconnect"
            );
            tokio::time::sleep(wait).await;
        }
    }
    let proxy = proxy_for(uri.scheme_str(), &host, port, |name| {
        std::env::var(name).ok()
    });
    let stream = match proxy {
        Some(proxy) => match tunnel(&proxy, &host, port).await {
            Ok(stream) => {
                if !PROXY_USED.swap(true, Ordering::Relaxed) {
                    tracing::info!(proxy = %proxy.endpoint(), "WebSocket dials go through the configured proxy");
                }
                stream
            }
            Err(err) => {
                // Never worse than before: a proxy that cannot tunnel still
                // leaves the direct route, which is all the dialer ever had.
                if !PROXY_FAILED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(proxy = %proxy.endpoint(), error = %err,
                        "WebSocket proxy tunnel failed; trying a direct connection");
                } else {
                    tracing::debug!(proxy = %proxy.endpoint(), error = %err,
                        "WebSocket proxy tunnel failed; trying a direct connection");
                }
                direct(&host, port).await?
            }
        },
        None => direct(&host, port).await?,
    };
    // Best-effort: a socket that works without NODELAY beats no socket.
    let _ = stream.set_nodelay(true);
    let (ws, _response) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, None, None).await?;
    crate::wake::notify_online();
    Ok(ws)
}

/// Cypher's room URLs name the bearer as a `token=` query parameter. Move it
/// into `Authorization` before the request leaves the process, so the bearer
/// never appears in a URL on the wire, in a proxy's logs or in the edge's
/// request logs. A request that already carries `Authorization` keeps it, and
/// the parameter is dropped either way.
fn lift_bearer(
    request: &mut tokio_tungstenite::tungstenite::http::Request<()>,
) -> Result<(), WsError> {
    use tokio_tungstenite::tungstenite::http::{
        HeaderValue, Uri, header::AUTHORIZATION, uri::PathAndQuery,
    };
    let Some(query) = request.uri().query() else {
        return Ok(());
    };
    let mut token = None;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| match pair.strip_prefix("token=") {
            Some(value) => {
                token = Some(percent_decode(value));
                false
            }
            None => true,
        })
        .collect();
    let Some(token) = token else {
        return Ok(());
    };
    let path = request.uri().path();
    let path_and_query = if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    };
    let mut parts = request.uri().clone().into_parts();
    parts.path_and_query = Some(
        PathAndQuery::try_from(path_and_query)
            .map_err(tokio_tungstenite::tungstenite::http::Error::from)?,
    );
    *request.uri_mut() =
        Uri::from_parts(parts).map_err(tokio_tungstenite::tungstenite::http::Error::from)?;
    if !request.headers().contains_key(AUTHORIZATION) && !token.is_empty() {
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(tokio_tungstenite::tungstenite::http::Error::from)?;
        value.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, value);
    }
    Ok(())
}

/// First proxy use and first proxy failure are worth a log line each; every
/// later dial repeats the same story at debug level.
static PROXY_USED: AtomicBool = AtomicBool::new(false);
static PROXY_FAILED: AtomicBool = AtomicBool::new(false);

/// Resolve and race a direct TCP connection to `host:port`.
async fn direct(host: &str, port: u16) -> io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    race_connect(interleave_families(addrs))
        .await
        .map_err(|err| io::Error::new(err.kind(), format!("{host}:{port}: {err}")))
}

/// An HTTP proxy the environment routes a dial through.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proxy {
    host: String,
    port: u16,
    /// `Basic ...` value for `Proxy-Authorization`, when the URL carried
    /// credentials. Never logged: [`Proxy::endpoint`] is what logs show.
    authorization: Option<String>,
}

impl Proxy {
    fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// The proxy a dial to `scheme://host:port` should use, read through `get`
/// (the environment in production). The same variables as reqwest, so both
/// transports reach the network the same way: `HTTPS_PROXY` for `wss`,
/// `HTTP_PROXY` for `ws`, then `ALL_PROXY`; upper case before lower; and
/// `NO_PROXY` excludes. Loopback is never proxied -- a proxy cannot reach this
/// machine's own services, and a local development Edge lives there.
fn proxy_for(
    scheme: Option<&str>,
    host: &str,
    port: u16,
    get: impl Fn(&str) -> Option<String>,
) -> Option<Proxy> {
    if is_loopback(host) {
        return None;
    }
    let var = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| get(name).filter(|value| !value.trim().is_empty()))
    };
    if var(&["NO_PROXY", "no_proxy"]).is_some_and(|list| no_proxy_matches(&list, host, port)) {
        return None;
    }
    let raw = match scheme {
        Some("wss") | Some("https") => var(&["HTTPS_PROXY", "https_proxy"]),
        _ => var(&["HTTP_PROXY", "http_proxy"]),
    }
    .or_else(|| var(&["ALL_PROXY", "all_proxy"]))?;
    let proxy = parse_proxy(&raw);
    if proxy.is_none() {
        tracing::debug!("proxy variable names an unsupported proxy; dialing directly");
    }
    proxy
}

fn is_loopback(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `NO_PROXY`: comma-separated; `*` matches everything; a domain matches
/// itself and its subdomains (a leading dot is optional); an IP or CIDR block
/// matches addresses; an entry may pin a port with `:port`.
fn no_proxy_matches(list: &str, host: &str, port: u16) -> bool {
    let host = host.to_ascii_lowercase();
    let ip = host.parse::<std::net::IpAddr>().ok();
    list.split(',')
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            // Split an optional port, leaving bare IPv6 literals intact.
            let (name, entry_port) = match entry.rsplit_once(':') {
                Some((name, p)) if !name.contains(':') || name.ends_with(']') => (
                    name.trim_matches(['[', ']']).to_string(),
                    p.parse::<u16>().ok(),
                ),
                _ => (entry.trim_matches(['[', ']']).to_string(), None),
            };
            if entry_port.is_some_and(|p| p != port) {
                return false;
            }
            if let Some(ip) = ip {
                if let Ok(entry_ip) = name.parse::<std::net::IpAddr>() {
                    return entry_ip == ip;
                }
                if let Some((net, bits)) = name.split_once('/') {
                    return cidr_contains(net, bits, ip);
                }
                return false;
            }
            let domain = name.trim_start_matches('.');
            !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
        })
}

fn cidr_contains(net: &str, bits: &str, ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    let (Ok(net), Ok(bits)) = (net.parse::<IpAddr>(), bits.parse::<u32>()) else {
        return false;
    };
    match (net, ip) {
        (IpAddr::V4(net), IpAddr::V4(ip)) if bits <= 32 => {
            let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            u32::from(net) & mask == u32::from(ip) & mask
        }
        (IpAddr::V6(net), IpAddr::V6(ip)) if bits <= 128 => {
            let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            u128::from(net) & mask == u128::from(ip) & mask
        }
        _ => false,
    }
}

/// `[http://][user:pass@]host[:port][/]`. Only plain-HTTP proxies can be
/// tunnelled here; `https://` and `socks` proxies return `None`, which leaves
/// the dial exactly as it always was.
fn parse_proxy(raw: &str) -> Option<Proxy> {
    let raw = raw.trim();
    let rest = match raw.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => rest,
        Some(_) => return None,
        None => raw,
    };
    let authority = rest.split('/').next()?;
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (host, after) = v6.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None if after.is_empty() => 80,
            None => return None,
        };
        (host.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse().ok()?),
            None => (hostport.to_string(), 80),
        }
    };
    if host.is_empty() {
        return None;
    }
    let authorization = userinfo.map(|userinfo| {
        let decoded = percent_decode(userinfo);
        format!("Basic {}", base64_encode(decoded.as_bytes()))
    });
    Some(Proxy {
        host,
        port,
        authorization,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = input.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Standard base64 (RFC 4648 §4), for the one header that needs it.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> shift) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Open a TCP tunnel to `host:port` through `proxy` with HTTP `CONNECT`
/// (RFC 9110 §9.3.6). The caller runs TLS and the WebSocket handshake over
/// the returned stream exactly as over a direct one.
async fn tunnel(proxy: &Proxy, host: &str, port: u16) -> io::Result<TcpStream> {
    let mut stream = direct(&proxy.host, proxy.port).await?;
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(authorization) = &proxy.authorization {
        request.push_str(&format!("Proxy-Authorization: {authorization}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::with_capacity(256);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= 8192 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "proxy CONNECT reply header too long",
            ));
        }
        // One byte at a time on purpose: anything past the blank line belongs
        // to the TLS handshake that follows, and must not be buffered away.
        head.push(stream.read_u8().await?);
    }
    let head = String::from_utf8_lossy(&head);
    let status_line = head.lines().next().unwrap_or_default();
    match status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
    {
        Some(200..=299) => Ok(stream),
        _ => Err(io::Error::other(format!(
            "proxy {} refused CONNECT to {target}: {status_line}",
            proxy.endpoint()
        ))),
    }
}

/// Race TCP connects over an already-ordered address list: one new attempt per
/// [`STAGGER`] tick (immediately on a failure), first success wins, losers are
/// dropped mid-flight.
async fn race_connect(mut queue: VecDeque<SocketAddr>) -> io::Result<TcpStream> {
    let Some(first) = queue.pop_front() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no addresses resolved",
        ));
    };
    let mut pending = FuturesUnordered::new();
    pending.push(TcpStream::connect(first));
    let stagger = tokio::time::sleep(STAGGER);
    tokio::pin!(stagger);

    loop {
        tokio::select! {
            res = pending.next(), if !pending.is_empty() => match res {
                Some(Ok(stream)) => return Ok(stream),
                Some(Err(err)) => {
                    // A failure advances the schedule immediately (§5).
                    match queue.pop_front() {
                        Some(addr) => {
                            pending.push(TcpStream::connect(addr));
                            stagger.as_mut().reset(tokio::time::Instant::now() + STAGGER);
                        }
                        // Last attempt standing: its error is the verdict.
                        None if pending.is_empty() => return Err(err),
                        None => {}
                    }
                }
                None => unreachable!("guarded on !pending.is_empty()"),
            },
            _ = stagger.as_mut(), if !queue.is_empty() => {
                if let Some(addr) = queue.pop_front() {
                    pending.push(TcpStream::connect(addr));
                }
                stagger.as_mut().reset(tokio::time::Instant::now() + STAGGER);
            }
        }
    }
}

/// Alternate address families starting with the resolver's first pick,
/// preserving resolver order within each family (RFC 8305 §4).
fn interleave_families(addrs: Vec<SocketAddr>) -> VecDeque<SocketAddr> {
    let first_is_v6 = addrs.first().is_some_and(SocketAddr::is_ipv6);
    let (preferred, other): (Vec<_>, Vec<_>) =
        addrs.into_iter().partition(|a| a.is_ipv6() == first_is_v6);
    let mut out = VecDeque::with_capacity(preferred.len() + other.len());
    let (mut preferred, mut other) = (preferred.into_iter(), other.into_iter());
    loop {
        match (preferred.next(), other.next()) {
            (None, None) => break,
            (a, b) => {
                out.extend(a);
                out.extend(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
