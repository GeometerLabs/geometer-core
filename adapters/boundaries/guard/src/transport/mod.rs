//! Guard's own transport (ADR-0052 slice 12): hyper on tokio for the listeners, and a pool of kept-alive connections
//! to the provider. `Guard::handle` and `admin::handle` are unchanged: a request is converted to the gateway's
//! `Request`, decided on a blocking thread, and the `Response` is converted back.
//!
//! `server.rs` (a thread per connection) stays behind `transport = "threads"` for one release, so behaviour can be
//! compared.

pub mod client;
pub mod otlp;
pub mod tls;

/// The header the transport sets from a verified client certificate. A request that arrives with it has it removed.
pub const VERIFIED_SUBJECT: &str = "x-geo-verified-subject";
/// The address a request came from, set by the transport (never taken from the client) for the admin record of a
/// refused sign-in (ADR-0052 slice 5).
pub const PEER_ADDR: &str = "x-geo-peer-addr";

use crate::engine::Guard;
use crate::server::{Gate, Life, Running};
use bytes::Bytes;
use geo_gateway::http::{Request, Response, json_response};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::json;
use std::cell::RefCell;
use std::convert::Infallible;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;

/// The shared runtime. It lives for the whole process (never dropped), so a `Guard` can be created and dropped from
/// any thread, inside or outside async code.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8)))
            .max_blocking_threads(1024)
            .thread_name("geo-guard-io")
            .enable_all()
            .build()
            .expect("the tokio runtime starts")
    })
}

/// Which transport serves. `GEO_GUARD_TRANSPORT` overrides the file (used to run one suite under both).
pub fn is_hyper(cfg: &crate::config::Config) -> bool {
    let v = std::env::var("GEO_GUARD_TRANSPORT").ok().or_else(|| cfg.transport.clone());
    !matches!(v.as_deref(), Some("threads"))
}

// ------------------------------------------------------------ cancellation

/// Set when the agent's connection goes away while its call is being handled.
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn is_set(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    fn set(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    pub async fn wait(&self) {
        loop {
            let n = self.notify.notified();
            if self.is_set() {
                return;
            }
            n.await;
        }
    }
}

/// Sets the signal when dropped: hyper drops the service future when the agent's connection closes.
struct HangUp(Arc<Cancel>);
impl Drop for HangUp {
    fn drop(&mut self) {
        self.0.set();
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Cancel>>> = const { RefCell::new(None) };
}

/// The hang-up signal of the call this thread is handling, if the call came through the hyper server.
pub(crate) fn current_cancel() -> Option<Arc<Cancel>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// How a stream that was passed on ended.
pub enum StreamEnd {
    Complete,
    /// The provider stopped, or the agent's connection closed, before the stream ended.
    Cut(String),
}

/// A reply the engine decided to pass on as it is produced (slice 14). `on_chunk` sees each piece, and `on_end` runs
/// once when the stream ends or is cut: that is where the call is settled.
/// Sees each piece of a passed-on stream.
pub type OnChunk = Box<dyn FnMut(&[u8]) + Send>;
/// Runs once when a passed-on stream ends or is cut.
pub type OnEnd = Box<dyn FnOnce(StreamEnd) + Send>;

pub struct StreamOut {
    pub body: Incoming,
    pub on_chunk: Option<OnChunk>,
    pub on_end: Option<OnEnd>,
}

thread_local! {
    static CAN_STREAM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SLOT: RefCell<Option<StreamOut>> = const { RefCell::new(None) };
}

/// Whether the call being handled on this thread can hand back a stream (only calls served by the hyper transport).
pub fn can_stream() -> bool {
    CAN_STREAM.with(|c| c.get())
}

/// Hand the transport a stream to pass on in place of the reply's body.
pub fn offer(s: StreamOut) {
    SLOT.with(|x| *x.borrow_mut() = Some(s));
}

fn with_call<R>(c: Arc<Cancel>, f: impl FnOnce() -> R) -> (R, Option<StreamOut>) {
    CURRENT.with(|s| *s.borrow_mut() = Some(c));
    CAN_STREAM.with(|s| s.set(true));
    let r = f();
    CURRENT.with(|s| *s.borrow_mut() = None);
    CAN_STREAM.with(|s| s.set(false));
    (r, SLOT.with(|x| x.borrow_mut().take()))
}

fn blocking<R>(f: impl FnOnce() -> R) -> R {
    if tokio::runtime::Handle::try_current().is_ok() { tokio::task::block_in_place(f) } else { f() }
}

/// The body of a passed-on stream: every piece goes to the agent as it arrives, and the end is reported once.
struct Pump {
    inner: Incoming,
    on_chunk: Option<OnChunk>,
    on_end: Option<OnEnd>,
}

impl Pump {
    fn finish(&mut self, end: StreamEnd) {
        if let Some(f) = self.on_end.take() {
            blocking(|| f(end));
        }
    }
}

impl hyper::body::Body for Pump {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, std::io::Error>>> {
        use std::task::Poll;
        let me = &mut *self;
        match std::pin::Pin::new(&mut me.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let (Some(d), Some(cb)) = (frame.data_ref(), me.on_chunk.as_mut()) {
                    blocking(|| cb(d));
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                me.finish(StreamEnd::Cut(e.to_string()));
                Poll::Ready(Some(Err(std::io::Error::other(e))))
            }
            Poll::Ready(None) => {
                me.finish(StreamEnd::Complete);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.finish(StreamEnd::Cut("the stream did not reach its end".into()));
    }
}

// ------------------------------------------------------------ the server

type Body = UnsyncBoxBody<Bytes, std::io::Error>;
type Handler = Arc<dyn Fn(&Request) -> Response + Send + Sync>;

fn full(b: Vec<u8>) -> Body {
    Full::new(Bytes::from(b)).map_err(|e| match e {}).boxed_unsync()
}

fn to_hyper(r: Response, close: bool) -> hyper::Response<Body> {
    to_hyper_with(r, close, None)
}

fn to_hyper_with(r: Response, close: bool, stream: Option<StreamOut>) -> hyper::Response<Body> {
    let mut b = hyper::Response::builder().status(r.status.clamp(100, 999));
    for (k, v) in r.headers.iter().filter(|(k, _)| !client::hop_by_hop(k)) {
        b = b.header(k.as_str(), v.as_str());
    }
    if close {
        b = b.header("connection", "close");
    }
    let body = match stream {
        Some(s) => Pump { inner: s.body, on_chunk: s.on_chunk, on_end: s.on_end }.boxed_unsync(),
        None => full(r.body),
    };
    b.body(body).unwrap_or_else(|_| hyper::Response::new(full(b"{}".to_vec())))
}

fn refusal(status: u16, msg: &str) -> Response {
    json_response(
        status,
        &json!({"error": msg, "guard": crate::engine::guard_error(status, "deny", serde_json::Value::Null)}),
    )
}

struct Port {
    life: Arc<Life>,
    handler: Handler,
    gate: Option<Arc<Gate>>,
    max_body: usize,
    /// Count calls in flight (the agent, admin and webhook ports do; the health port does not).
    count: bool,
    spans: Option<Arc<otlp::Spans>>,
    kind: &'static str,
    tls: Option<tokio_rustls::TlsAcceptor>,
    front: Option<(std::net::IpAddr, String)>,
}

/// What is known about one connection.
struct Peer {
    ip: Option<std::net::IpAddr>,
    /// The subject of the client certificate the TLS handshake verified.
    subject: Option<String>,
}

async fn serve_request(
    port: Arc<Port>,
    peer: Arc<Peer>,
    req: hyper::Request<Incoming>,
) -> Result<hyper::Response<Body>, Infallible> {
    let started = std::time::SystemTime::now();
    let (parts, body) = req.into_parts();
    let body = match Limited::new(body, port.max_body).collect().await {
        Ok(b) => b.to_bytes().to_vec(),
        Err(e) => {
            let big = e.to_string().contains("length limit");
            let r = refusal(
                if big { 413 } else { 400 },
                &format!("bad request: {}", if big { "body too large" } else { "unreadable body" }),
            );
            return Ok(to_hyper(r, true));
        }
    };
    let mut greq = Request {
        method: parts.method.as_str().to_string(),
        path: parts.uri.path_and_query().map_or_else(|| parts.uri.path().to_string(), |p| p.as_str().to_string()),
        headers: parts
            .headers
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect(),
        body,
    };
    // Identity from a client certificate: only from this connection's own handshake, or from the one local front that is
    // configured; the same header from anyone else is dropped.
    greq.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(VERIFIED_SUBJECT) && !k.eq_ignore_ascii_case(PEER_ADDR));
    if let Some(ip) = peer.ip {
        greq.headers.push((PEER_ADDR.to_string(), ip.to_string()));
    }
    let forwarded = port.front.as_ref().and_then(|(ip, name)| {
        let from_front = peer.ip == Some(*ip);
        let v = greq.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
        greq.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        if from_front { v } else { None }
    });
    if let Some(s) = peer.subject.clone().or(forwarded) {
        greq.headers.push((VERIFIED_SUBJECT.to_string(), s));
    }
    let cancel = Arc::new(Cancel::default());
    let _hang_up = HangUp(cancel.clone());
    let life = port.life.clone();
    if port.count {
        life.in_flight.fetch_add(1, Ordering::SeqCst);
    }
    let p2 = port.clone();
    let joined = tokio::task::spawn_blocking(move || {
        let _flight = p2.count.then(|| crate::server::OwnedFlight(p2.life.clone()));
        let ((reply, greq), stream) = with_call(cancel, || match &p2.gate {
            Some(g) => match g.enter(&greq) {
                Ok(_place) => ((p2.handler)(&greq), greq),
                Err(busy) => (busy, greq),
            },
            None => ((p2.handler)(&greq), greq),
        });
        (reply, greq, stream)
    })
    .await;
    let (reply, greq, stream) = match joined {
        Ok(x) => x,
        Err(_) => {
            // The handler panicked: the call is not known to have been decided or sent.
            return Ok(to_hyper(refusal(500, "internal error in the Guard"), true));
        }
    };
    if let Some(s) = &port.spans {
        s.record(port.kind, &greq, reply.status, started);
    }
    // A Guard that was told to stop answers what it is already handling and closes.
    let close = life.draining.load(Ordering::SeqCst);
    Ok(to_hyper_with(reply, close, stream))
}

async fn serve_io<I>(io: I, port: Arc<Port>, peer: Arc<Peer>)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let svc = hyper::service::service_fn(move |r| serve_request(port.clone(), peer.clone(), r));
    let mut b = hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
    b.http1().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(30));
    b.http2().timer(TokioTimer::new());
    let _ = b.serve_connection(TokioIo::new(io), svc).await;
}

async fn accept_loop(listener: tokio::net::TcpListener, port: Arc<Port>, stop: Arc<AtomicBool>) {
    loop {
        let Ok((sock, from)) = listener.accept().await else { continue };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let _ = sock.set_nodelay(true);
        let port = port.clone();
        tokio::spawn(async move {
            let mut peer = Peer { ip: Some(from.ip()), subject: None };
            match port.tls.clone() {
                None => serve_io(sock, port, Arc::new(peer)).await,
                Some(acceptor) => {
                    // A failed or slow handshake (a certificate that is not accepted) just closes the connection.
                    let Ok(Ok(tls)) = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(sock)).await else {
                        return;
                    };
                    peer.subject =
                        tls.get_ref().1.peer_certificates().and_then(|c| c.first()).and_then(tls::subject_of);
                    serve_io(tls, port, Arc::new(peer)).await
                }
            }
        });
    }
}

fn spawn_port(l: TcpListener, port: Port, stop: &Arc<AtomicBool>) -> std::io::Result<String> {
    let addr = l.local_addr()?.to_string();
    l.set_nonblocking(true)?;
    let stop = stop.clone();
    let port = Arc::new(port);
    let _g = runtime().enter();
    let l = tokio::net::TcpListener::from_std(l)?;
    runtime().spawn(accept_loop(l, port, stop));
    Ok(addr)
}

/// Bind the ports and serve them on the shared runtime.
pub fn start(g: Arc<Guard>) -> std::io::Result<Running> {
    let proxy = TcpListener::bind(&g.cfg().listen)?;
    let adm = TcpListener::bind(&g.cfg().admin_listen)?;
    let hook = g.cfg().webhook.as_ref().map(|w| TcpListener::bind(&w.listen)).transpose()?;
    let health = g.cfg().health_listen.as_ref().map(TcpListener::bind).transpose()?;
    let stop = Arc::new(AtomicBool::new(false));
    let life = Arc::new(Life::default());
    let acceptor = match &g.cfg().listen_tls {
        Some(t) => {
            Some(tokio_rustls::TlsAcceptor::from(tls::server_config(t, stop.clone()).map_err(std::io::Error::other)?))
        }
        None => None,
    };
    let front = match &g.cfg().trusted_front {
        Some(f) => Some((f.address.parse().map_err(std::io::Error::other)?, f.identity_header.clone())),
        None => None,
    };
    let spans = g.cfg().otlp_endpoint.as_ref().map(|e| otlp::Spans::start(e, &g.cfg().deployment));
    let max_body = g.cfg().max_body_bytes.map_or(1024 * 1024, |b| b.min(geo_gateway::http::MAX_BODY as u64) as usize);
    let port = |handler: Handler, gate: Option<Arc<Gate>>, max_body: usize, count: bool, kind: &'static str| Port {
        // TLS and a trusted front belong to the agent and admin ports; the health and webhook ports stay plain.
        tls: if matches!(kind, "agent" | "admin") { acceptor.clone() } else { None },
        front: if matches!(kind, "agent" | "admin") { front.clone() } else { None },
        life: life.clone(),
        handler,
        gate,
        max_body,
        count,
        spans: if count { spans.clone() } else { None },
        kind,
    };
    let proxy_addr = spawn_port(
        proxy,
        port(
            {
                let g = g.clone();
                Arc::new(move |r| g.handle(r))
            },
            Some(Arc::new(Gate::new(&g.cfg()))),
            max_body,
            true,
            "agent",
        ),
        &stop,
    )?;
    let admin_addr = spawn_port(
        adm,
        port(
            {
                let g = g.clone();
                Arc::new(move |r| crate::admin::handle(&g, r))
            },
            None,
            geo_gateway::http::MAX_BODY,
            true,
            "admin",
        ),
        &stop,
    )?;
    let webhook_addr = hook
        .map(|h| {
            spawn_port(
                h,
                port(
                    {
                        let g = g.clone();
                        Arc::new(move |r| crate::webhook::handle(&g, r))
                    },
                    None,
                    geo_gateway::http::MAX_BODY,
                    true,
                    "webhook",
                ),
                &stop,
            )
        })
        .transpose()?;
    let health_addr = health
        .map(|h| {
            let (gh, lh, pa) = (g.clone(), life.clone(), proxy_addr.clone());
            spawn_port(
                h,
                port(
                    Arc::new(move |r| crate::server::health_reply(&gh, &lh, &pa, r)),
                    None,
                    64 * 1024,
                    false,
                    "health",
                ),
                &stop,
            )
        })
        .transpose()?;
    crate::reconcile::spawn(g.clone(), g.cfg().reconcile_interval_ms.unwrap_or(30_000), stop.clone());
    crate::selfcheck::spawn(g.clone(), stop.clone());
    crate::licence::spawn(g.clone(), stop.clone());
    Ok(Running { proxy: proxy_addr, admin: admin_addr, webhook: webhook_addr, health: health_addr, stop, life })
}
