//! The provider client (ADR-0052 slice 12): kept-alive connections to the provider, reused across calls.
//!
//! What does not change from the thread transport: the TLS handshake (certificate, name and pin) completes before any
//! request byte is written, so a refused certificate or an unreachable provider is "not sent". Everything after the
//! first byte is "unknown" unless hyper hands the request back unsent (a pooled connection that turned out to be
//! closed), in which case the call is tried once more on a fresh connection: nothing had reached the provider.

use super::Cancel;
use bytes::Bytes;
use geo_gateway::http::{Request, Response};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::{TrySendError, http1, http2};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

/// The largest provider reply Guard reads (same as the gateway's body limit).
const MAX_REPLY: usize = 16 * 1024 * 1024;
/// A pooled connection idle for longer than this is not reused: providers close idle connections after a few seconds
/// (Node's default is 5), and a request written into a closing connection is an unknown outcome.
const IDLE: Duration = Duration::from_secs(4);
const MAX_IDLE: usize = 64;

/// What happened to one request.
pub enum Sent {
    /// Nothing reached the provider.
    NotSent(String),
    /// The request may or may not have been acted on.
    Unknown(String),
    Reply(Response),
    /// A reply that streams: the head, and the body still to be read.
    Stream(StreamHead),
}

/// The head of a reply whose body is still being produced.
#[derive(Debug)]
pub struct StreamHead {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: hyper::body::Incoming,
}

/// Replies passed on as they are produced.
fn is_stream(headers: &[(String, String)]) -> bool {
    let ct = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or(String::new(), |(_, v)| v.to_ascii_lowercase());
    ["text/event-stream", "application/x-ndjson", "application/stream+json"].iter().any(|t| ct.starts_with(t))
}

/// One way to send: an HTTP/1.1 connection used by one request at a time, or a shared HTTP/2 connection.
enum Sender {
    H1(http1::SendRequest<Full<Bytes>>),
    H2(http2::SendRequest<Full<Bytes>>),
}

impl Sender {
    async fn try_send(
        &mut self,
        r: hyper::Request<Full<Bytes>>,
    ) -> Result<hyper::Response<hyper::body::Incoming>, TrySendError<hyper::Request<Full<Bytes>>>> {
        match self {
            Sender::H1(s) => s.try_send_request(r).await,
            Sender::H2(s) => s.try_send_request(r).await,
        }
    }
}

struct Idle {
    sender: http1::SendRequest<Full<Bytes>>,
    since: Instant,
}

pub struct Pool {
    addr: String,
    server_name: Option<String>,
    tls: Option<Arc<ClientConfig>>,
    timeout: Duration,
    idle: Mutex<Vec<Idle>>,
    /// The provider's HTTP/2 connection, when it chose HTTP/2 in the handshake.
    h2: Mutex<Option<http2::SendRequest<Full<Bytes>>>>,
    connects: AtomicU64,
    reuses: AtomicU64,
}

impl Pool {
    pub fn new(addr: &str, server_name: Option<String>, tls: Option<Arc<ClientConfig>>, timeout_ms: u64) -> Pool {
        Pool {
            addr: addr.to_string(),
            server_name,
            tls,
            timeout: Duration::from_millis(timeout_ms.max(1)),
            idle: Mutex::new(Vec::new()),
            h2: Mutex::new(None),
            connects: AtomicU64::new(0),
            reuses: AtomicU64::new(0),
        }
    }

    /// (new connections opened, requests that reused a connection).
    pub fn stats(&self) -> (u64, u64) {
        (self.connects.load(Ordering::SeqCst), self.reuses.load(Ordering::SeqCst))
    }

    /// Idle provider connections that this pool still sees as open (a provider's close is seen when its connection
    /// task reads it; tests wait for that before the next call, D67).
    pub fn open_idle(&self) -> usize {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|i| !i.sender.is_closed()).count()
    }

    /// Send one request and read the whole reply. Blocks the calling thread (a blocking-pool or plain thread, never a
    /// runtime worker).
    ///
    /// With `allow_stream`, a reply that is a stream (server-sent events, newline-delimited JSON) is not read: its head
    /// and body come back as [`Sent::Stream`].
    pub fn send(&self, req: &Request, allow_stream: bool) -> Sent {
        let cancel = super::current_cancel();
        super::runtime().block_on(self.send_async(req, cancel, allow_stream))
    }

    fn take_idle(&self) -> Option<Sender> {
        {
            let h2 = self.h2.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = h2.as_ref().filter(|s| !s.is_closed()) {
                return Some(Sender::H2(s.clone()));
            }
        }
        let mut v = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(i) = v.pop() {
            if i.since.elapsed() < IDLE && !i.sender.is_closed() {
                return Some(Sender::H1(i.sender));
            }
        }
        None
    }

    fn give_back(&self, sender: Sender) {
        let Sender::H1(sender) = sender else { return };
        if sender.is_closed() {
            return;
        }
        let mut v = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        v.retain(|i| !i.sender.is_closed() && i.since.elapsed() < IDLE);
        if v.len() < MAX_IDLE {
            v.push(Idle { sender, since: Instant::now() });
        }
    }

    /// Send the request and read the reply's head: the connection to use and the response, with its body unread.
    async fn head(&self, req: &Request) -> Result<(Sender, hyper::Response<hyper::body::Incoming>), Sent> {
        let mut fresh_only = false;
        loop {
            let (mut sender, reused) = match if fresh_only { None } else { self.take_idle() } {
                Some(s) => (s, true),
                None => (self.connect().await?, false),
            };
            let hreq = build(req, &self.addr, matches!(sender, Sender::H2(_))).map_err(Sent::NotSent)?;
            if reused {
                self.reuses.fetch_add(1, Ordering::SeqCst);
            }
            match sender.try_send(hreq).await {
                Ok(resp) => return Ok((sender, resp)),
                Err(e) => {
                    // hyper returns the request when it was never written (the pooled connection was closed).
                    if e.message().is_some() {
                        if reused && !fresh_only {
                            fresh_only = true;
                            continue;
                        }
                        return Err(Sent::NotSent(format!(
                            "the provider closed the connection before the request was sent: {}",
                            e.error()
                        )));
                    }
                    return Err(Sent::Unknown(format!(
                        "the request may or may not have reached the provider: {}",
                        e.error()
                    )));
                }
            }
        }
    }

    async fn send_async(&self, req: &Request, cancel: Option<Arc<Cancel>>, allow_stream: bool) -> Sent {
        if cancel.as_ref().is_some_and(|c| c.is_set()) {
            return Sent::NotSent("the agent hung up before the call was sent".into());
        }
        let started = Instant::now();
        let work = async {
            let (sender, resp) = match self.head(req).await {
                Ok(x) => x,
                Err(s) => return s,
            };
            let (parts, body) = resp.into_parts();
            let status = parts.status.as_u16();
            let headers: Vec<(String, String)> = parts
                .headers
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
                .collect();
            if allow_stream && is_stream(&headers) {
                // The reply is passed on as it is produced; the caller settles when it ends.
                return Sent::Stream(StreamHead { status, headers, body });
            }
            match Limited::new(body, MAX_REPLY).collect().await {
                Ok(b) => {
                    self.give_back(sender);
                    Sent::Reply(Response { status, headers, body: b.to_bytes().to_vec() })
                }
                Err(e) => Sent::Unknown(format!("the provider's reply was cut off: {e}")),
            }
        };
        let left = self.timeout.saturating_sub(started.elapsed());
        let timed = async {
            match tokio::time::timeout(left.max(Duration::from_millis(1)), work).await {
                Ok(s) => s,
                Err(_) => Sent::Unknown("no reply from the provider in time".into()),
            }
        };
        match cancel {
            Some(c) => tokio::select! {
                s = timed => s,
                _ = c.wait() => Sent::Unknown("the agent hung up while the call was in flight; the provider may have acted on it".into()),
            },
            None => timed.await,
        }
    }

    async fn connect(&self) -> Result<Sender, Sent> {
        let tcp = match tokio::time::timeout(self.timeout.min(Duration::from_secs(5)), TcpStream::connect(&self.addr))
            .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(Sent::NotSent(e.to_string())),
            Err(_) => return Err(Sent::NotSent(format!("connecting to {} timed out", self.addr))),
        };
        let _ = tcp.set_nodelay(true);
        self.connects.fetch_add(1, Ordering::SeqCst);
        match (&self.tls, &self.server_name) {
            (Some(cfg), Some(name)) => {
                let sn = ServerName::try_from(name.clone()).map_err(|_| {
                    Sent::NotSent(format!("the provider's certificate was refused: {name} is not a valid name"))
                })?;
                let tls = match tokio_rustls::TlsConnector::from(cfg.clone()).connect(sn, tcp).await {
                    Ok(t) => t,
                    Err(e) => {
                        let inner = e.get_ref().map(|i| i.to_string()).unwrap_or_else(|| e.to_string());
                        return Err(Sent::NotSent(if e.kind() == std::io::ErrorKind::InvalidData {
                            format!("the provider's certificate was refused: {inner}")
                        } else {
                            format!("TLS handshake failed: {inner}")
                        }));
                    }
                };
                if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                    let (s, conn) = http2::handshake(hyper_util::rt::TokioExecutor::new(), TokioIo::new(tls))
                        .await
                        .map_err(|e| Sent::NotSent(e.to_string()))?;
                    tokio::spawn(async move {
                        let _ = conn.await;
                    });
                    *self.h2.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.clone());
                    return Ok(Sender::H2(s));
                }
                handshake(TokioIo::new(tls)).await
            }
            _ => handshake(TokioIo::new(tcp)).await,
        }
    }
}

async fn handshake<T>(io: TokioIo<T>) -> Result<Sender, Sent>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (sender, conn) = http1::handshake(io).await.map_err(|e| Sent::NotSent(e.to_string()))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(Sender::H1(sender))
}

/// Headers hyper frames itself, or that belong to one connection only.
pub(super) fn hop_by_hop(name: &str) -> bool {
    ["connection", "keep-alive", "transfer-encoding", "content-length", "upgrade", "proxy-connection", "te", "trailer"]
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h))
}

fn build(req: &Request, host: &str, h2: bool) -> Result<hyper::Request<Full<Bytes>>, String> {
    // HTTP/2 names its target with a scheme and an authority (the Host header's value) instead of a Host header.
    let authority = req.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host")).map_or(host, |(_, v)| v.as_str());
    let target = if h2 { format!("https://{authority}{}", req.path) } else { req.path.clone() };
    let uri: hyper::Uri = target.parse().map_err(|e| format!("not a request path ({e})"))?;
    let method = hyper::Method::from_bytes(req.method.as_bytes()).map_err(|e| format!("not a method ({e})"))?;
    let mut b = hyper::Request::builder().method(method).uri(uri);
    for (k, v) in req.headers.iter().filter(|(k, _)| !hop_by_hop(k) && (!h2 || !k.eq_ignore_ascii_case("host"))) {
        b = b.header(k.as_str(), v.as_str());
    }
    if !h2 && !req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        b = b.header("host", host);
    }
    b.body(Full::new(Bytes::from(req.body.clone()))).map_err(|e| format!("not a request ({e})"))
}
