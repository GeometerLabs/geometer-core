//! Metrics and one JSON log line per decision (ADR-0052 slice 5).
//!
//! Counters, gauges and histograms with OpenTelemetry names (`http.server.request.duration`,
//! `geo_guard.decisions`, ...), rendered as Prometheus text on the health port at `/metrics`. Labels are the
//! outcome, the operation (named in the policy bundle, so a small fixed set), the phase and the cause. They never carry
//! an agent id, a tenant, a path, an argument or any value from a request.
//!
//! The log line has the decision id, the outcome, the operation, the rules and what each decided, and the digest of the
//! call, never the arguments or the reason texts (which can quote them).

use geo_contracts::GuardDecision;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

/// Histogram bucket bounds in seconds (the OpenTelemetry defaults for request durations).
const BUCKETS: [f64; 11] = [0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 10.0];

#[derive(Default)]
struct Hist {
    counts: [u64; BUCKETS.len()],
    sum: f64,
    n: u64,
}

type Labels = Vec<(&'static str, String)>;

#[derive(Default)]
struct Inner {
    counters: BTreeMap<(&'static str, Labels), u64>,
    hists: BTreeMap<(&'static str, Labels), Hist>,
    gauges: BTreeMap<&'static str, f64>,
}

#[derive(Default)]
pub struct Telemetry {
    inner: Mutex<Inner>,
    log_json: std::sync::atomic::AtomicBool,
    /// When each key (a source address) was last allowed through [`Telemetry::allow`].
    last: Mutex<BTreeMap<String, u64>>,
    /// Test hook: log lines are kept here instead of being written to stdout.
    captured: Mutex<Option<Vec<String>>>,
}

/// The name a Prometheus scrape shows: dots to underscores, `_total` on counters, `_seconds` on durations.
fn prom(name: &str) -> String {
    name.replace('.', "_")
}

/// Label values are escaped as the text format requires.
fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn render_labels(l: &Labels, extra: Option<(&str, String)>) -> String {
    let mut parts: Vec<String> = l.iter().map(|(k, v)| format!("{k}=\"{}\"", esc(v))).collect();
    if let Some((k, v)) = extra {
        parts.push(format!("{k}=\"{}\"", esc(&v)));
    }
    if parts.is_empty() { String::new() } else { format!("{{{}}}", parts.join(",")) }
}

impl Telemetry {
    pub fn new(json_logs: bool) -> Telemetry {
        let t = Telemetry::default();
        t.log_json.store(json_logs, std::sync::atomic::Ordering::SeqCst);
        t
    }

    /// Keep log lines in memory (tests).
    pub fn capture_logs(&self) {
        *self.captured.lock().unwrap_or_else(|e| e.into_inner()) = Some(vec![]);
    }

    pub fn captured_logs(&self) -> Vec<String> {
        self.captured.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
    }

    /// Add one to a counter. `name` is the OpenTelemetry name; the text format adds `_total`.
    pub fn count(&self, name: &'static str, labels: &[(&'static str, &str)]) {
        let key = (name, labels.iter().map(|(k, v)| (*k, v.to_string())).collect::<Labels>());
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()).counters.entry(key).or_insert(0) += 1;
    }

    pub fn observe(&self, name: &'static str, labels: &[(&'static str, &str)], d: Duration) {
        let key = (name, labels.iter().map(|(k, v)| (*k, v.to_string())).collect::<Labels>());
        let s = d.as_secs_f64();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let h = g.hists.entry(key).or_default();
        for (i, b) in BUCKETS.iter().enumerate() {
            if s <= *b {
                h.counts[i] += 1;
            }
        }
        h.sum += s;
        h.n += 1;
    }

    /// The time one step of a call took (`decide`, `admit`, `send`, `settle`).
    pub fn phase(&self, phase: &str, d: Duration) {
        self.observe("geo_guard.phase.duration", &[("phase", phase)], d);
    }

    pub fn set_gauge(&self, name: &'static str, v: f64) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).gauges.insert(name, v);
    }

    /// The current value of a counter, for tests.
    pub fn counter(&self, name: &'static str, labels: &[(&'static str, &str)]) -> u64 {
        let key = (name, labels.iter().map(|(k, v)| (*k, v.to_string())).collect::<Labels>());
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).counters.get(&key).copied().unwrap_or(0)
    }

    /// A decision reached its final record: count it and, when configured, log one JSON line.
    pub fn decision(&self, d: &GuardDecision) {
        self.count("geo_guard.decisions", &[("outcome", d.outcome.as_str()), ("operation", &d.operation)]);
        if let Some(c) = &d.fail_cause {
            let action = d.fail_action.map(|a| a.as_str()).unwrap_or("none");
            self.count("geo_guard.fail_policy_uses", &[("cause", c.as_str()), ("action", action)]);
        }
        if self.log_json.load(std::sync::atomic::Ordering::SeqCst) || self.captured.lock().is_ok_and(|c| c.is_some()) {
            self.log_line(&decision_line(d));
        }
    }

    fn log_line(&self, line: &J) {
        let s = line.to_string();
        let mut cap = self.captured.lock().unwrap_or_else(|e| e.into_inner());
        match cap.as_mut() {
            Some(v) => v.push(s),
            None => {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{s}");
            }
        }
    }

    /// Whether something keyed by `key` may be recorded now: once per `every_ms` per key, and the table is bounded.
    /// A flood of refused sign-ins is counted every time but written to the evidence ledger once a minute per source.
    pub fn allow(&self, key: &str, now_ms: u64, every_ms: u64) -> bool {
        let mut m = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() > 1024 {
            m.clear();
        }
        match m.get(key) {
            Some(t) if now_ms.saturating_sub(*t) < every_ms => false,
            _ => {
                m.insert(key.to_string(), now_ms);
                true
            }
        }
    }

    /// Prometheus text (version 0.0.4) of everything recorded.
    pub fn render(&self) -> String {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = String::new();
        let mut seen = std::collections::BTreeSet::new();
        for ((name, labels), v) in &g.counters {
            let n = format!("{}_total", prom(name));
            if seen.insert(n.clone()) {
                out.push_str(&format!("# TYPE {n} counter\n"));
            }
            out.push_str(&format!("{n}{} {v}\n", render_labels(labels, None)));
        }
        for (name, v) in &g.gauges {
            let n = prom(name);
            out.push_str(&format!("# TYPE {n} gauge\n{n} {v}\n"));
        }
        for ((name, labels), h) in &g.hists {
            let n = format!("{}_seconds", prom(name));
            if seen.insert(n.clone()) {
                out.push_str(&format!("# TYPE {n} histogram\n"));
            }
            for (i, b) in BUCKETS.iter().enumerate() {
                out.push_str(&format!(
                    "{n}_bucket{} {}\n",
                    render_labels(labels, Some(("le", b.to_string()))),
                    h.counts[i]
                ));
            }
            out.push_str(&format!("{n}_bucket{} {}\n", render_labels(labels, Some(("le", "+Inf".into()))), h.n));
            out.push_str(&format!(
                "{n}_sum{} {}\n{n}_count{} {}\n",
                render_labels(labels, None),
                h.sum,
                render_labels(labels, None),
                h.n
            ));
        }
        out
    }
}

/// One decision as a log line. The arguments appear only as their digest.
pub fn decision_line(d: &GuardDecision) -> J {
    json!({
        "ts_ms": d.at_ms,
        "event": "decision",
        "id": d.id.as_str(),
        "operation": d.operation,
        "outcome": d.outcome.as_str(),
        "enforced": d.enforced,
        "dispatched": d.dispatched,
        // Reason texts can quote a value the call carried, so only the rules and what each decided are logged.
        "rules": d.evaluations.iter().map(|e| json!({"rule": e.rule.as_str(), "decision": format!("{:?}", e.decision)})).collect::<Vec<_>>(),
        "call_digest": d.call.as_str(),
    })
}

impl crate::engine::Guard {
    /// Bring the gauges up to date from the store before a scrape: held approvals, unknown outcomes and their
    /// backlog for reconciliation. A store that cannot be read leaves the last values and counts an error.
    pub fn refresh_gauges(&self) {
        match self.store.counts() {
            Ok(c) => {
                let get = |k: &str| c.get(k).copied().unwrap_or(0) as f64;
                self.telemetry.set_gauge("geo_guard.held_approvals", get("pending_approvals"));
                self.telemetry.set_gauge("geo_guard.unknown_outcomes", get("unknown_intents"));
                self.telemetry.set_gauge("geo_guard.acknowledged_intents", get("acknowledged_intents"));
            }
            Err(_) => self.telemetry.count("geo_guard.store_errors", &[("where", "metrics")]),
        }
        let cutoff = (self.clock)().saturating_sub(self.cfg().upstream_timeout_ms);
        if let Ok(rows) = self.store.intents_to_reconcile(cutoff, 10_000) {
            self.telemetry.set_gauge("geo_guard.reconcile.backlog", rows.len() as f64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_gauges_and_histograms_render_as_prometheus_text() {
        let t = Telemetry::new(false);
        t.count("geo_guard.decisions", &[("outcome", "allow"), ("operation", "refund")]);
        t.count("geo_guard.decisions", &[("outcome", "allow"), ("operation", "refund")]);
        t.count("geo_guard.decisions", &[("outcome", "deny"), ("operation", "send")]);
        t.set_gauge("geo_guard.unknown_outcomes", 3.0);
        t.observe("http.server.request.duration", &[("http_response_status_code", "200")], Duration::from_millis(7));
        t.observe("http.server.request.duration", &[("http_response_status_code", "200")], Duration::from_millis(300));
        let text = t.render();
        assert!(text.contains("# TYPE geo_guard_decisions_total counter\n"), "{text}");
        assert!(text.contains("geo_guard_decisions_total{outcome=\"allow\",operation=\"refund\"} 2\n"), "{text}");
        assert!(text.contains("geo_guard_decisions_total{outcome=\"deny\",operation=\"send\"} 1\n"), "{text}");
        assert!(text.contains("# TYPE geo_guard_unknown_outcomes gauge\ngeo_guard_unknown_outcomes 3\n"), "{text}");
        assert!(text.contains("# TYPE http_server_request_duration_seconds histogram\n"), "{text}");
        let b = |le: &str| {
            format!("http_server_request_duration_seconds_bucket{{http_response_status_code=\"200\",le=\"{le}\"}}")
        };
        assert!(text.contains(&format!("{} 0\n", b("0.005"))), "{text}");
        assert!(text.contains(&format!("{} 1\n", b("0.01"))), "{text}");
        assert!(text.contains(&format!("{} 2\n", b("0.5"))), "{text}");
        assert!(text.contains(&format!("{} 2\n", b("+Inf"))), "{text}");
        assert!(
            text.contains("http_server_request_duration_seconds_count{http_response_status_code=\"200\"} 2\n"),
            "{text}"
        );
    }

    #[test]
    fn label_values_are_escaped() {
        let t = Telemetry::new(false);
        t.count("geo_guard.x", &[("k", "a\"b\\c\nd")]);
        assert!(t.render().contains("geo_guard_x_total{k=\"a\\\"b\\\\c\\nd\"} 1\n"));
    }

    #[test]
    fn a_source_is_let_through_once_per_window() {
        let t = Telemetry::new(false);
        assert!(t.allow("10.0.0.1:1", 1_000, 60_000));
        assert!(!t.allow("10.0.0.1:1", 30_000, 60_000));
        assert!(t.allow("10.0.0.2:1", 30_000, 60_000));
        assert!(t.allow("10.0.0.1:1", 61_001, 60_000));
    }
}
