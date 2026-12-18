//! HTTP/1.1 connection pools per transport origin, dialed and timed by hand.
//!
//! Owning the dial is what makes the phase log honest: DNS, TCP and TLS are
//! measured where they happen, and the socket's fd is captured before the
//! stream disappears into hyper, so the ACK watcher always has a handle.
//!
//! HTTP/1.1 on purpose. hyper's h1 client has no h2 path at all and the TLS
//! config pins ALPN to `http/1.1`, because an agent abort must *close the
//! connection* — that disconnect is what stops the engine generating. On a
//! pooled h2 connection an early close left the engine running to max_tokens,
//! because only the stream ended while the shared connection stayed up.
//! HTTP/1.1 gives each request its own connection, so cancelling the request
//! closes it.
//!
//! Routes in one [`Router`](crate::router::Router) that point at the same
//! `(scheme, host, port)` origin share a single idle pool, so a warm socket
//! opened by one mount or model serves another without paying a fresh dial.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::Uri;
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::body::{ClockSlot, TimedBody, TimedIo};
use crate::clock::PhaseClock;

/// 300s keeps the pooled upstream connection through any realistic pause
/// between agent requests. httpx's 5s default expired it and re-paid
/// dns+tcp+tls (~70ms) on nearly every request that followed a few idle
/// seconds — the bug this constant exists to prevent.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
pub const MAX_IDLE: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum UpstreamError {
    Connect(io::Error),
    Body(String),
    Resolve(String),
    Protocol(hyper::Error),
    Timeout(&'static str),
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpstreamError::Body(e) => write!(f, "BodyError({e})"),
            UpstreamError::Connect(e) => write!(f, "ConnectError({e})"),
            UpstreamError::Resolve(host) => write!(f, "ResolveError({host})"),
            UpstreamError::Protocol(e) => write!(f, "ProtocolError({e})"),
            UpstreamError::Timeout(phase) => write!(f, "Timeout({phase})"),
        }
    }
}

/// A live connection plus the two handles the phase log needs from it.
struct PooledConn {
    driver: tokio::task::JoinHandle<()>,
    send: SendRequest<TimedBody>,
    slot: Arc<ClockSlot>,
    fd: RawFd,
    idle_since: Instant,
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        // Abort any ACK watcher before tearing down the driver so its dup'd
        // descriptor cannot keep the upstream TCP socket open after cancellation.
        self.slot.clear();
        // Dropping a send future alone need not stop hyper's detached driver.
        // A cancelled request must close its socket, even before headers arrive.
        self.driver.abort();
    }
}

/// Plain or TLS, resolved once at dial time so the hot path stays monomorphic.
enum Stream {
    Plain(TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
}

macro_rules! delegate {
    ($self:ident, $method:ident $(, $arg:expr)*) => {
        match &mut *$self {
            Stream::Plain(s) => Pin::new(s).$method($($arg),*),
            Stream::Tls(s) => Pin::new(s.as_mut()).$method($($arg),*),
        }
    };
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        delegate!(self, poll_read, cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        delegate!(self, poll_write, cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        delegate!(self, poll_write_vectored, cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Stream::Plain(s) => s.is_write_vectored(),
            Stream::Tls(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        delegate!(self, poll_flush, cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        delegate!(self, poll_shutdown, cx)
    }
}

/// Transport origin key for sharing idle HTTP/1.1 connections across routes
/// that differ only in their path prefix.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct OriginKey {
    secure: bool,
    host: String,
    port: u16,
}

fn canonical_host(host: &str) -> String {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => host.to_ascii_lowercase(),
    }
}

/// Idle HTTP/1.1 connections to one `(scheme, host, port)` origin.
pub(crate) struct IdlePool {
    idle: Mutex<VecDeque<PooledConn>>,
}

impl IdlePool {
    pub(crate) fn new() -> Self {
        IdlePool {
            idle: Mutex::new(VecDeque::new()),
        }
    }

    fn checkout(&self) -> Option<PooledConn> {
        let mut stale = Vec::new();
        let found = {
            let mut idle = self.idle.lock().unwrap();
            let mut found = None;
            while let Some(conn) = idle.pop_back() {
                if conn.idle_since.elapsed() < IDLE_TIMEOUT && !conn.send.is_closed() {
                    found = Some(conn);
                    break;
                }
                stale.push(conn);
            }
            found
        };
        drop(stale);
        found
    }

    fn put(&self, mut conn: PooledConn) {
        if conn.send.is_closed() {
            return;
        }
        conn.slot.clear();
        conn.idle_since = Instant::now();
        let mut evicted = Vec::new();
        {
            let mut idle = self.idle.lock().unwrap();
            let mut kept = VecDeque::with_capacity(idle.len());
            while let Some(existing) = idle.pop_front() {
                if existing.idle_since.elapsed() < IDLE_TIMEOUT && !existing.send.is_closed() {
                    kept.push_back(existing);
                } else {
                    evicted.push(existing);
                }
            }
            *idle = kept;
            if idle.len() >= MAX_IDLE
                && let Some(oldest) = idle.pop_front()
            {
                evicted.push(oldest);
            }
            idle.push_back(conn);
        }
        drop(evicted);
    }

    pub(crate) fn idle_count(&self) -> usize {
        let mut stale = Vec::new();
        let count = {
            let mut idle = self.idle.lock().unwrap();
            let mut kept = VecDeque::with_capacity(idle.len());
            while let Some(existing) = idle.pop_front() {
                if existing.idle_since.elapsed() < IDLE_TIMEOUT && !existing.send.is_closed() {
                    kept.push_back(existing);
                } else {
                    stale.push(existing);
                }
            }
            *idle = kept;
            idle.len()
        };
        drop(stale);
        count
    }
}

/// Shares one [`IdlePool`] per `(scheme, host, port)` origin while building a
/// router, and hands back the distinct pools so router-wide counts never
/// double-count shared sockets.
#[derive(Default)]
pub(crate) struct OriginPools {
    by_origin: HashMap<OriginKey, Arc<IdlePool>>,
    ordered: Vec<Arc<IdlePool>>,
}

impl OriginPools {
    fn get_or_insert(&mut self, key: OriginKey) -> Arc<IdlePool> {
        if let Some(pool) = self.by_origin.get(&key) {
            return Arc::clone(pool);
        }
        let pool = Arc::new(IdlePool::new());
        self.ordered.push(Arc::clone(&pool));
        self.by_origin.insert(key, Arc::clone(&pool));
        pool
    }

    pub(crate) fn into_pools(self) -> Vec<Arc<IdlePool>> {
        self.ordered
    }
}

struct ParsedUpstream {
    base_path: String,
    base: String,
    authority: String,
    host: String,
    port: u16,
    secure: bool,
}

impl ParsedUpstream {
    fn parse(base: &str) -> Result<Self, String> {
        let uri: Uri = base
            .parse()
            .map_err(|e| format!("invalid upstream URL: {e}"))?;
        let authority = uri.authority().ok_or("upstream URL has no host")?;
        let secure = match uri.scheme_str() {
            Some("https") => true,
            None => return Err("upstream URL requires http:// or https://".into()),
            Some("http") => false,
            Some(other) => return Err(format!("unsupported upstream scheme {other}")),
        };
        if uri.query().is_some() || base.contains('#') || authority.as_str().contains('@') {
            return Err("upstream URL must not contain credentials, query or fragment".into());
        }
        let host = authority.host();
        if host.is_empty() || host == "[]" {
            return Err("upstream URL has no host".into());
        }
        // http::Uri::port_u16 returns None for both absent and malformed ports.
        // Only an absent port should route traffic to the scheme's default.
        let port = match &authority.as_str()[host.len()..] {
            "" if secure => 443,
            "" => 80,
            suffix => suffix
                .strip_prefix(':')
                .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|&port| port != 0)
                .ok_or("upstream URL needs a port between 1 and 65535")?,
        };
        // The Host header keeps the port only when it is not the default, the
        // same shape httpx puts on the wire.
        let authority = match (secure, port) {
            (true, 443) | (false, 80) => host.to_owned(),
            _ => format!("{host}:{port}"),
        };
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .to_owned();
        Ok(ParsedUpstream {
            base_path: uri.path().trim_end_matches('/').to_owned(),
            base: base.trim_end_matches('/').to_string(),
            authority,
            host,
            port,
            secure,
        })
    }

    fn origin_key(&self) -> OriginKey {
        OriginKey {
            secure: self.secure,
            host: canonical_host(&self.host),
            port: self.port,
        }
    }
}

pub struct Upstream {
    pub telemetry: Arc<crate::telemetry::Telemetry>,
    pub base_path: String,
    pub base: String,
    pub authority: String,
    host: String,
    port: u16,
    tls: Option<Arc<rustls::ClientConfig>>,
    idle: Arc<IdlePool>,
}

impl Upstream {
    pub fn new(base: &str, tls: Option<Arc<rustls::ClientConfig>>) -> Result<Self, String> {
        Self::with_telemetry(base, tls, Arc::default())
    }
    pub fn with_telemetry(
        base: &str,
        tls: Option<Arc<rustls::ClientConfig>>,
        telemetry: Arc<crate::telemetry::Telemetry>,
    ) -> Result<Self, String> {
        let parsed = ParsedUpstream::parse(base)?;
        let tls = if parsed.secure {
            Some(tls.unwrap_or_else(crate::server::tls_config))
        } else {
            None
        };
        Ok(Self::from_parts(
            parsed,
            tls,
            telemetry,
            Arc::new(IdlePool::new()),
        ))
    }

    pub(crate) fn with_shared_pool(
        base: &str,
        tls: &mut Option<Arc<rustls::ClientConfig>>,
        telemetry: Arc<crate::telemetry::Telemetry>,
        pools: &mut OriginPools,
    ) -> Result<Self, String> {
        let parsed = ParsedUpstream::parse(base)?;
        let tls = if parsed.secure {
            Some(Arc::clone(
                tls.get_or_insert_with(crate::server::tls_config),
            ))
        } else {
            None
        };
        let idle = pools.get_or_insert(parsed.origin_key());
        Ok(Self::from_parts(parsed, tls, telemetry, idle))
    }

    fn from_parts(
        parsed: ParsedUpstream,
        tls: Option<Arc<rustls::ClientConfig>>,
        telemetry: Arc<crate::telemetry::Telemetry>,
        idle: Arc<IdlePool>,
    ) -> Self {
        Upstream {
            telemetry,
            base_path: parsed.base_path,
            base: parsed.base,
            authority: parsed.authority,
            host: parsed.host,
            port: parsed.port,
            tls,
            idle,
        }
    }

    pub(crate) fn pool(&self) -> &Arc<IdlePool> {
        &self.idle
    }

    fn checkout(&self) -> Option<PooledConn> {
        self.idle.checkout()
    }

    fn put(&self, conn: PooledConn) {
        self.idle.put(conn);
    }

    pub fn idle_count(&self) -> usize {
        self.idle.idle_count()
    }

    async fn dial(&self, clock: &PhaseClock) -> Result<PooledConn, UpstreamError> {
        let started = Instant::now();
        let addrs: Vec<_> = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio::net::lookup_host((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| UpstreamError::Timeout("dns"))?
        .map_err(|_| UpstreamError::Resolve(self.host.clone()))?
        .collect();
        clock.set_dns(started.elapsed());
        if addrs.is_empty() {
            return Err(UpstreamError::Resolve(self.host.clone()));
        }

        let started = Instant::now();
        let (tcp, handshake) = tokio::time::timeout(CONNECT_TIMEOUT, connect_any(&addrs))
            .await
            .map_err(|_| UpstreamError::Timeout("connect"))?
            .map_err(UpstreamError::Connect)?;
        // Nagle would hold a small request back waiting for more; every
        // millisecond here rides on a 233ms round trip.
        let _ = tcp.set_nodelay(true);
        clock.set_tcp(started.elapsed());
        // Each handshake crossed the path at least once, which is as soon as
        // this connection can acknowledge an upload.
        let slot: Arc<ClockSlot> = Arc::default();
        slot.ack_floor().observe(handshake);

        // Capture the fd before the stream moves into TLS and then into hyper.
        let fd = tcp.as_raw_fd();
        let stream = match &self.tls {
            None => Stream::Plain(tcp),
            Some(config) => {
                let started = Instant::now();
                let name = rustls::pki_types::ServerName::try_from(self.host.clone())
                    .map_err(|_| UpstreamError::Resolve(self.host.clone()))?;
                let tls = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    TlsConnector::from(Arc::clone(config)).connect(name, tcp),
                )
                .await
                .map_err(|_| UpstreamError::Timeout("tls"))?
                .map_err(UpstreamError::Connect)?;
                let secured = started.elapsed();
                clock.set_tls(secured);
                slot.ack_floor().observe(secured);
                Stream::Tls(Box::new(tls))
            }
        };

        let io = TokioIo::new(TimedIo::new(
            stream,
            Arc::clone(&slot),
            Arc::clone(&self.telemetry),
        ));
        let (send, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(UpstreamError::Protocol)?;
        // The driver must run for the connection's whole life. Dropping the
        // response body later makes hyper close the socket from in here, which
        // is exactly how an agent abort reaches the engine.
        let driver = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(PooledConn {
            driver,
            send,
            slot,
            fd,
            idle_since: Instant::now(),
        })
    }

    /// Send one request, reusing a pooled connection when one is warm.
    ///
    /// A pooled connection can be closed by the far end between the check and
    /// the send, so a reused connection gets exactly one retry on a fresh dial
    /// — `try_send_request` hands the request back untouched for it.
    pub async fn send(
        self: &Arc<Self>,
        request: http::Request<TimedBody>,
        clock: Arc<PhaseClock>,
    ) -> Result<(http::Response<Incoming>, Lease), UpstreamError> {
        let mut request = request;
        if let Some(conn) = self.checkout() {
            match self.dispatch(conn, request, Arc::clone(&clock)).await {
                Ok(done) => return Ok(done),
                Err(Retry::Fatal(err)) => return Err(err),
                Err(Retry::Again(returned)) => request = *returned,
            }
        }
        let conn = self.dial(&clock).await?;
        match self.dispatch(conn, request, clock).await {
            Ok(done) => Ok(done),
            Err(Retry::Fatal(err)) => Err(err),
            Err(Retry::Again(_)) => Err(UpstreamError::Connect(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "upstream closed a freshly dialed connection",
            ))),
        }
    }

    async fn dispatch(
        self: &Arc<Self>,
        mut conn: PooledConn,
        request: http::Request<TimedBody>,
        clock: Arc<PhaseClock>,
    ) -> Result<(http::Response<Incoming>, Lease), Retry> {
        let measure_tcp = clock.measuring_tcp();
        clock.set_fd(conn.fd);
        conn.slot.set(clock);
        if conn.send.ready().await.is_err() {
            return Err(Retry::Again(Box::new(request)));
        }
        let result = conn.send.try_send_request(request).await;
        if measure_tcp {
            // A quick reply can beat the first poll of the ACK watcher.
            conn.slot.response_headers();
        }
        match result {
            Ok(response) => Ok((
                response,
                Lease {
                    conn: Some(conn),
                    upstream: Arc::clone(self),
                },
            )),
            Err(mut err) => match err.take_message() {
                Some(returned) => Err(Retry::Again(Box::new(returned))),
                None => Err(Retry::Fatal(UpstreamError::Protocol(err.into_error()))),
            },
        }
    }
}

/// Boxed because a retry is the cold path: the request only comes back when a
/// pooled connection turned out to be dead.
enum Retry {
    Again(Box<http::Request<TimedBody>>),
    Fatal(UpstreamError),
}

/// RFC 8305-style connection attempt delay so a blackholed address family does
/// not consume the whole connect budget before the alternate family is tried.
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(250);

fn interleave_families(addrs: &[std::net::SocketAddr]) -> Vec<std::net::SocketAddr> {
    let Some(&first) = addrs.first() else {
        return Vec::new();
    };
    let mut primary = VecDeque::new();
    let mut secondary = VecDeque::new();
    for &addr in addrs {
        if addr.is_ipv6() == first.is_ipv6() {
            primary.push_back(addr);
        } else {
            secondary.push_back(addr);
        }
    }
    let mut ordered = Vec::with_capacity(addrs.len());
    while !primary.is_empty() || !secondary.is_empty() {
        if let Some(addr) = primary.pop_front() {
            ordered.push(addr);
        }
        if let Some(addr) = secondary.pop_front() {
            ordered.push(addr);
        }
    }
    ordered
}

/// One attempt and how long its own handshake took: the round trip to that
/// address, without the time spent on the attempts before it.
async fn connect_timed(addr: std::net::SocketAddr) -> io::Result<(TcpStream, Duration)> {
    let started = Instant::now();
    let stream = TcpStream::connect(addr).await?;
    Ok((stream, started.elapsed()))
}

async fn connect_any(addrs: &[std::net::SocketAddr]) -> io::Result<(TcpStream, Duration)> {
    let ordered = interleave_families(addrs);
    let mut iter = ordered.into_iter();
    let Some(first) = iter.next() else {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "no address",
        ));
    };
    let mut pending = tokio::task::JoinSet::new();
    pending.spawn(connect_timed(first));
    let mut last = io::Error::new(io::ErrorKind::AddrNotAvailable, "no address");
    let mut next_addr = iter.next();

    while !pending.is_empty() || next_addr.is_some() {
        if let Some(addr) = next_addr {
            tokio::select! {
                joined = pending.join_next(), if !pending.is_empty() => {
                    match joined {
                        Some(Ok(Ok(connected))) => return Ok(connected),
                        Some(Ok(Err(err))) => {
                            last = err;
                            next_addr = iter.next();
                            pending.spawn(connect_timed(addr));
                        }
                        Some(Err(err)) => {
                            last = io::Error::other(err);
                            next_addr = iter.next();
                            pending.spawn(connect_timed(addr));
                        }
                        None => {}
                    }
                }
                _ = tokio::time::sleep(HAPPY_EYEBALLS_DELAY) => {
                    next_addr = iter.next();
                    pending.spawn(connect_timed(addr));
                }
            }
        } else if let Some(joined) = pending.join_next().await {
            match joined {
                Ok(Ok(connected)) => return Ok(connected),
                Ok(Err(err)) => last = err,
                Err(err) => last = io::Error::other(err),
            }
        }
    }
    Err(last)
}

/// Holds the connection for as long as its response body is being read.
///
/// Returned to the pool only by `release`, which the relay calls after reading
/// the body to completion. Every other end — an agent abort, an error, a
/// half-read stream — drops the lease, and a connection that still owes bytes
/// must not be reused.
pub struct Lease {
    conn: Option<PooledConn>,
    upstream: Arc<Upstream>,
}

impl Lease {
    pub fn release(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.upstream.put(conn);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first request on a connection is the one most likely to carry a
    /// whole conversation, so the floor cannot wait for an upload to set it.
    #[tokio::test]
    async fn a_dial_seeds_the_acknowledgement_floor_from_its_own_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let upstream = Upstream::new(&url, None).unwrap();
        let clock = PhaseClock::new();
        let conn = upstream.dial(&clock).await.unwrap();
        let floor = conn.slot.ack_floor().seen().expect("seeded at dial");
        let connect = Duration::from_secs_f64(clock.tcp().unwrap());
        assert!(floor <= connect, "{floor:?} against a {connect:?} connect");
    }

    #[test]
    fn an_invalid_upstream_authority_never_selects_a_default_port() {
        for url in [
            "http://example.test:65536/api",
            "https://example.test:abc",
            "http://example.test:+80",
            "http://example.test:",
            "http://example.test:0",
            "http://:8080",
            "http://[::1]:65536",
            "https://[::1]extra:443",
        ] {
            assert!(Upstream::new(url, None).is_err(), "{url}");
        }
        for (url, port) in [
            ("http://example.test", 80),
            ("https://[::1]", 443),
            ("http://example.test:65535/api", 65535),
            ("https://[::1]:00080/api", 80),
        ] {
            assert_eq!(Upstream::new(url, None).unwrap().port, port, "{url}");
        }
    }

    #[test]
    fn ipv6_keeps_brackets_in_http_authorities_but_not_dns_or_tls_names() {
        let upstream = Upstream::new("https://[::1]:8443/api", None).unwrap();
        assert_eq!(upstream.host, "::1");
        assert_eq!(upstream.authority, "[::1]:8443");
        assert_eq!(upstream.port, 8443);
        assert_eq!(upstream.base_path, "/api");
        assert!(upstream.tls.is_some());
        let standard = Upstream::new("http://[::1]/", None).unwrap();
        assert_eq!(standard.authority, "[::1]");
    }

    #[test]
    fn interleave_families_alternates_ipv6_and_ipv4() {
        let v6_a: std::net::SocketAddr = "[::1]:443".parse().unwrap();
        let v6_b: std::net::SocketAddr = "[::2]:443".parse().unwrap();
        let v4_a: std::net::SocketAddr = "127.0.0.1:443".parse().unwrap();
        let v4_b: std::net::SocketAddr = "127.0.0.2:443".parse().unwrap();
        assert_eq!(
            interleave_families(&[v6_a, v6_b, v4_a, v4_b]),
            vec![v6_a, v4_a, v6_b, v4_b]
        );
        assert_eq!(interleave_families(&[v4_a, v6_a]), vec![v4_a, v6_a]);
    }

    #[test]
    fn origin_pools_share_same_origin_and_separate_distinct_origins() {
        let mut pools = OriginPools::default();
        let mut tls = None;
        let telemetry: Arc<crate::telemetry::Telemetry> = Arc::default();

        let http_a = Upstream::with_shared_pool(
            "http://Example.COM/anthropic",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        let http_b = Upstream::with_shared_pool(
            "http://example.com:80/codex",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        assert!(Arc::ptr_eq(http_a.pool(), http_b.pool()));
        assert!(tls.is_none());

        let v6_a = Upstream::with_shared_pool(
            "https://[::1]:8443/a",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        let v6_b = Upstream::with_shared_pool(
            "https://[0:0:0:0:0:0:0:1]:8443/b",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        assert!(Arc::ptr_eq(v6_a.pool(), v6_b.pool()));
        assert!(Arc::ptr_eq(
            v6_a.tls.as_ref().unwrap(),
            v6_b.tls.as_ref().unwrap()
        ));

        let other_port = Upstream::with_shared_pool(
            "http://example.com:8080/a",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        let other_scheme = Upstream::with_shared_pool(
            "https://example.com/a",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();
        let other_host = Upstream::with_shared_pool(
            "http://other.example/a",
            &mut tls,
            Arc::clone(&telemetry),
            &mut pools,
        )
        .unwrap();

        assert!(!Arc::ptr_eq(http_a.pool(), other_port.pool()));
        assert!(!Arc::ptr_eq(http_a.pool(), other_scheme.pool()));
        assert!(!Arc::ptr_eq(http_a.pool(), other_host.pool()));
        assert!(!Arc::ptr_eq(http_a.pool(), v6_a.pool()));
        assert_eq!(pools.into_pools().len(), 5);
    }
}
