//! Listeners: the agent-facing proxy and the operator-facing admin port.
//! Std threads only (one per connection), like the gateway.

use crate::admin;
use crate::engine::Guard;
use geo_gateway::http::{Request, Response, json_response, read_request, read_request_max, write_response};
use serde_json::json;
use std::collections::HashMap;
use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the process is doing, shared by the listeners: whether it was told to stop, and how many
/// requests are being handled right now.
#[derive(Debug, Default)]
pub(crate) struct Life {
    pub(crate) draining: AtomicBool,
    pub(crate) in_flight: AtomicU64,
}

/// Counts one request in flight until dropped, owning its share of the counters (the hyper transport moves it into a
/// blocking task). The caller has already added one.
pub(crate) struct OwnedFlight(pub(crate) Arc<Life>);
impl Drop for OwnedFlight {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Counts one request in flight until dropped (also when the handler panics).
struct Flight<'a>(&'a Life);
impl<'a> Flight<'a> {
    fn new(l: &'a Life) -> Self {
        l.in_flight.fetch_add(1, Ordering::SeqCst);
        Flight(l)
    }
}
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Limits on calls in flight on the agent port (ADR-0052 slice 6): over this whole process, and per credential.
/// Over a limit the Guard answers 503 with `Retry-After` at once, before it reads the store or the provider, so
/// a flood cannot take the Guard down and the calls already running finish.
pub(crate) struct Gate {
    total: AtomicU64,
    max_total: u64,
    max_agent: u64,
    per: Mutex<HashMap<String, u64>>,
}

pub(crate) struct Permit<'a> {
    gate: &'a Gate,
    key: String,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.gate.total.fetch_sub(1, Ordering::SeqCst);
        let mut m = self.gate.per.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

impl Gate {
    pub(crate) fn new(cfg: &crate::config::Config) -> Gate {
        Gate {
            total: AtomicU64::new(0),
            max_total: cfg.max_in_flight.unwrap_or(256),
            max_agent: cfg.max_in_flight_per_agent.unwrap_or(64),
            per: Mutex::new(HashMap::new()),
        }
    }

    /// Take a place, or say why not. 0 turns a limit off.
    pub(crate) fn enter(&self, req: &Request) -> Result<Permit<'_>, Response> {
        let key = crate::engine::credential_key(req);
        let n = self.total.fetch_add(1, Ordering::SeqCst) + 1;
        let mut m = self.per.lock().unwrap_or_else(|e| e.into_inner());
        let mine = m.get(&key).copied().unwrap_or(0) + 1;
        if (self.max_total > 0 && n > self.max_total) || (self.max_agent > 0 && mine > self.max_agent) {
            self.total.fetch_sub(1, Ordering::SeqCst);
            return Err(busy());
        }
        m.insert(key.clone(), mine);
        Ok(Permit { gate: self, key })
    }
}

/// "Guard is busy; nothing was sent": 503 with `Retry-After`, and the same `guard.code/sent/retry` as other refusals.
fn busy() -> Response {
    let mut r = json_response(
        503,
        &json!({"error": "Guard is busy; nothing was sent",
            "guard": crate::engine::guard_error(503, "deny", json!({"code": "busy", "reason": "too many calls in flight; try again shortly"}))}),
    );
    r.headers.push(("Retry-After".into(), "1".into()));
    r
}

#[derive(Debug)]
pub struct Running {
    pub proxy: String,
    pub admin: String,
    /// The provider-events port, when configured (M3).
    pub webhook: Option<String>,
    /// The health listener (`/healthz`, `/readyz`), when configured.
    pub health: Option<String>,
    pub(crate) stop: Arc<AtomicBool>,
    pub(crate) life: Arc<Life>,
}

impl Running {
    /// Stop accepting and release both ports (connections in flight finish).
    /// The `geo-guard` binary runs until it is killed; embedding tests use this.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        for a in
            [Some(&self.proxy), Some(&self.admin), self.webhook.as_ref(), self.health.as_ref()].into_iter().flatten()
        {
            let _ = TcpStream::connect(a);
        }
    }

    /// The same self-check as `/healthz`: the proxy port answers its reserved path within two seconds. A stuck
    /// proxy fails it (the connection is accepted by the kernel but never answered), which is what the systemd
    /// watchdog and the supervisor rely on.
    pub fn alive(&self) -> bool {
        proxy_answers(&self.proxy)
    }

    /// Calls being handled right now, on every port.
    pub fn in_flight(&self) -> u64 {
        self.life.in_flight.load(Ordering::SeqCst)
    }

    /// Report "draining" on `/readyz`; calls are still accepted.
    pub fn begin_drain(&self) {
        self.life.draining.store(true, Ordering::SeqCst);
    }

    /// Graceful stop: report draining and keep serving for `drain_ms`, stop accepting (the ports
    /// are released, so a new connection is refused), then wait up to `wait_ms` for calls in
    /// flight. Returns whether every call finished.
    pub fn shutdown(&self, drain_ms: u64, wait_ms: u64) -> bool {
        self.begin_drain();
        std::thread::sleep(Duration::from_millis(drain_ms));
        self.stop();
        let end = Instant::now() + Duration::from_millis(wait_ms);
        while self.in_flight() > 0 {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

fn serve<F>(c: TcpStream, life: &Life, max_body: usize, f: F)
where
    F: Fn(&Request) -> geo_gateway::http::Response,
{
    let Ok(mut w) = c.try_clone() else { return };
    let mut r = BufReader::new(c);
    loop {
        match read_request_max(&mut r, max_body) {
            Ok(Some(mut req)) => {
                // Only the hyper transport verifies a client certificate; nothing in a request is believed.
                req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(crate::transport::VERIFIED_SUBJECT));
                let close = geo_gateway::http::header(&req.headers, "connection")
                    .is_some_and(|c| c.eq_ignore_ascii_case("close"));
                let _flight = Flight::new(life);
                let reply = f(&req);
                // A Guard that was told to stop answers what it is already handling and closes.
                if write_response(&mut w, &reply).is_err() || close || life.draining.load(Ordering::SeqCst) {
                    return;
                }
            }
            Ok(None) => return,
            Err(e) => {
                let big = e.to_string().contains("too large");
                let status = if big { 413 } else { 400 };
                let _ = write_response(
                    &mut w,
                    &json_response(
                        status,
                        &json!({"error": format!("bad request: {e}"),
                            "guard": crate::engine::guard_error(status, "deny", serde_json::Value::Null)}),
                    ),
                );
                if big {
                    // Let the sender finish (up to 4 MiB or 2 s) so the close is a clean FIN and the 413 is
                    // received, not lost to a connection reset.
                    use std::io::Read;
                    let _ = w.shutdown(std::net::Shutdown::Write);
                    let _ = w.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = std::io::copy(&mut r.by_ref().take(4 * 1024 * 1024), &mut std::io::sink());
                }
                return;
            }
        }
    }
}

/// Bind both listeners and serve them on background threads. Returns the
/// bound addresses (so `:0` works in tests).
pub fn start(g: Arc<Guard>) -> std::io::Result<Running> {
    if crate::transport::is_hyper(&g.cfg()) { crate::transport::start(g) } else { start_threads(g) }
}

/// The earlier transport: a thread per connection, a new provider connection per call.
pub fn start_threads(g: Arc<Guard>) -> std::io::Result<Running> {
    let proxy = TcpListener::bind(&g.cfg().listen)?;
    let adm = TcpListener::bind(&g.cfg().admin_listen)?;
    let hook = match &g.cfg().webhook {
        Some(w) => Some(TcpListener::bind(&w.listen)?),
        None => None,
    };
    let health = match &g.cfg().health_listen {
        Some(h) => Some(TcpListener::bind(h)?),
        None => None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let life = Arc::new(Life::default());
    let running = Running {
        health: health.as_ref().map(|h| h.local_addr().map(|a| a.to_string())).transpose()?,
        life: life.clone(),
        proxy: proxy.local_addr()?.to_string(),
        admin: adm.local_addr()?.to_string(),
        webhook: hook.as_ref().map(|h| h.local_addr().map(|a| a.to_string())).transpose()?,
        stop: stop.clone(),
    };
    if let Some(h) = health {
        let (gh, stop_h, lh, proxy_addr) = (g.clone(), stop.clone(), life.clone(), running.proxy.clone());
        std::thread::spawn(move || {
            for c in h.incoming().flatten() {
                if stop_h.load(Ordering::SeqCst) {
                    return;
                }
                let (g, l, p) = (gh.clone(), lh.clone(), proxy_addr.clone());
                std::thread::spawn(move || {
                    let Ok(mut w) = c.try_clone() else { return };
                    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                    if let Ok(Some(req)) = read_request(&mut BufReader::new(c)) {
                        let _ = write_response(&mut w, &health_reply(&g, &l, &p, &req));
                    }
                });
            }
        });
    }
    if let Some(hook) = hook {
        let (gw, stop3, l) = (g.clone(), stop.clone(), life.clone());
        std::thread::spawn(move || {
            for c in hook.incoming().flatten() {
                if stop3.load(Ordering::SeqCst) {
                    return;
                }
                let (g, l) = (gw.clone(), l.clone());
                std::thread::spawn(move || {
                    serve(c, &l, geo_gateway::http::MAX_BODY, |req| crate::webhook::handle(&g, req))
                });
            }
        });
    }
    // Background reconciliation of uncertain and acknowledged effects (M3): every 30 s unless
    // configured otherwise; 0 turns it off.
    crate::reconcile::spawn(g.clone(), g.cfg().reconcile_interval_ms.unwrap_or(30_000), stop.clone());
    crate::selfcheck::spawn(g.clone(), stop.clone());
    crate::licence::spawn(g.clone(), stop.clone());
    let gp = g.clone();
    let gate = Arc::new(Gate::new(&g.cfg()));
    let max_body = g.cfg().max_body_bytes.map_or(1024 * 1024, |b| b.min(geo_gateway::http::MAX_BODY as u64) as usize);
    let (stop2, lp, la) = (stop.clone(), life.clone(), life);
    std::thread::spawn(move || {
        for c in proxy.incoming().flatten() {
            if stop2.load(Ordering::SeqCst) {
                return;
            }
            let (g, l, gate) = (gp.clone(), lp.clone(), gate.clone());
            std::thread::spawn(move || {
                serve(c, &l, max_body, |req| match gate.enter(req) {
                    Ok(_place) => g.handle(req),
                    Err(busy) => busy,
                })
            });
        }
    });
    std::thread::spawn(move || {
        for c in adm.incoming().flatten() {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let (g, l) = (g.clone(), la.clone());
            let source = c.peer_addr().map(|a| a.to_string()).ok();
            std::thread::spawn(move || {
                serve(c, &l, geo_gateway::http::MAX_BODY, |req| admin::handle_from(&g, req, source.as_deref()))
            });
        }
    });
    Ok(running)
}

/// The proxy answers its reserved `/__geo` path (a 403, before the store is touched) within two seconds.
fn proxy_answers(proxy: &str) -> bool {
    crate::util::probe(proxy, "/__geo/health", Duration::from_secs(2)) == Some(403)
}

/// `/healthz` (is the process serving?) and `/readyz` (should it be sent calls?). No token and no
/// details: only "ok", "starting", "draining" or "self_check_failed" leave the process.
///
/// Liveness succeeds when the proxy port answers its reserved `/__geo` path, which is answered
/// before the store is touched, so a slow store never makes a Guard look dead. Readiness also needs
/// an active policy in the store, and fails once the Guard is draining.
pub(crate) fn health_reply(g: &Arc<Guard>, life: &Life, proxy: &str, req: &Request) -> geo_gateway::http::Response {
    let path = req.path.split('?').next().unwrap_or("");
    if req.method != "GET" && req.method != "HEAD" {
        return json_response(405, &json!({"status": "method not allowed"}));
    }
    let draining = life.draining.load(Ordering::SeqCst);
    match path {
        "/healthz" => {
            // The listener may already be closed during the last moments of a drain.
            let up = proxy_answers(proxy);
            if up || draining {
                json_response(200, &json!({"status": if draining { "draining" } else { "ok" }}))
            } else {
                json_response(503, &json!({"status": "starting"}))
            }
        }
        "/readyz" => {
            if draining {
                json_response(503, &json!({"status": "draining"}))
            } else if g.tripwire_failure().is_some() {
                // The Guard's own tripwires would have been allowed: it protects nothing and should be sent no calls.
                json_response(503, &json!({"status": "self_check_failed"}))
            } else if matches!(g.store.active(), Ok(Some(_))) {
                json_response(200, &json!({"status": "ok"}))
            } else {
                json_response(503, &json!({"status": "starting"}))
            }
        }
        // Prometheus text; no agent id, argument or path in any label.
        "/metrics" => {
            g.refresh_gauges();
            geo_gateway::http::Response {
                status: 200,
                headers: vec![("Content-Type".into(), "text/plain; version=0.0.4; charset=utf-8".into())],
                body: g.telemetry.render().into_bytes(),
            }
        }
        _ => json_response(404, &json!({"status": "not found"})),
    }
}
