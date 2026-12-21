//! One span per call, sent to an OpenTelemetry collector when `otlp_endpoint` is set (OTLP/HTTP, JSON encoding, plain
//! HTTP to `host:port`; put a collector next to Guard, as the OpenTelemetry docs suggest). Spans carry the method, the
//! route without its query and without any credential, the status and the duration: never a body or a header.
//! Sending is best effort and never delays or changes a call.

use geo_gateway::http::Request;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub struct Spans {
    tx: mpsc::Sender<Value>,
}

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// The route as a span may show it: no query, and the credential of a `/_geo_agent/<token>/...` path removed.
fn route(path: &str) -> String {
    let bare = path.split('?').next().unwrap_or("");
    match bare.strip_prefix("/_geo_agent/") {
        Some(rest) => format!("/_geo_agent/<credential>/{}", rest.split_once('/').map_or("", |(_, r)| r)),
        None => bare.to_string(),
    }
}

impl Spans {
    pub fn start(endpoint: &str, service: &str) -> std::sync::Arc<Spans> {
        let (tx, mut rx) = mpsc::channel::<Value>(1024);
        let host = endpoint.trim_start_matches("http://").trim_end_matches('/').to_string();
        let service = service.to_string();
        super::runtime().spawn(async move {
            let mut batch = Vec::new();
            loop {
                let first = rx.recv().await;
                let Some(first) = first else { return };
                batch.push(first);
                // Collect what arrives within a short moment into one request.
                let _ = tokio::time::timeout(Duration::from_millis(200), async {
                    while batch.len() < 256 {
                        match rx.recv().await {
                            Some(s) => batch.push(s),
                            None => break,
                        }
                    }
                })
                .await;
                let body = json!({"resourceSpans": [{
                    "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": format!("geo-guard:{service}")}}]},
                    "scopeSpans": [{"scope": {"name": "geo-guard"}, "spans": std::mem::take(&mut batch)}]
                }]});
                let _ = tokio::time::timeout(Duration::from_secs(5), post(&host, body.to_string())).await;
            }
        });
        std::sync::Arc::new(Spans { tx })
    }

    pub fn record(&self, kind: &str, req: &Request, status: u16, started: SystemTime) {
        let end = SystemTime::now();
        let attr = |k: &str, v: Value| json!({"key": k, "value": v});
        let span = json!({
            "traceId": crate::util::random_hex(16),
            "spanId": crate::util::random_hex(8),
            "name": format!("guard.{kind}"),
            "kind": 2,
            "startTimeUnixNano": nanos(started).to_string(),
            "endTimeUnixNano": nanos(end).to_string(),
            "attributes": [
                attr("http.request.method", json!({"stringValue": req.method})),
                attr("http.route", json!({"stringValue": route(&req.path)})),
                attr("http.response.status_code", json!({"intValue": status.to_string()})),
            ],
            "status": {"code": if status >= 500 { 2 } else { 1 }},
        });
        let _ = self.tx.try_send(span);
    }
}

async fn post(host: &str, body: String) -> Result<(), String> {
    use http_body_util::{BodyExt, Full};
    use hyper_util::rt::TokioIo;
    let tcp = tokio::net::TcpStream::connect(host).await.map_err(|e| e.to_string())?;
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await.map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/v1/traces")
        .header("host", host)
        .header("content-type", "application/json")
        .body(Full::new(bytes::Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let resp = sender.send_request(req).await.map_err(|e| e.to_string())?;
    let _ = resp.into_body().collect().await;
    Ok(())
}
