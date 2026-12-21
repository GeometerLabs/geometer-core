//! Declared and inferred, side by side. Hand-written declarations win: the
//! merged files are the declared text with inferred blocks appended for what
//! it does not cover. This module compares what a project declares with what
//! inference alone would have said about the same hosts, so the merge report
//! can list agreements, conflicts (declared kept) and each side's extras.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    pub subject: String,
    pub what: String,
    pub declared: String,
    pub inferred: String,
    /// Always `declared`: explicit declarations win.
    pub kept: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    pub agree: Vec<String>,
    pub conflicts: Vec<Conflict>,
    /// Declared operations inference did not find (`tool.operation`).
    pub declared_only: Vec<String>,
    /// Operations inference found on a declared host that the declarations lack.
    pub inferred_only: Vec<String>,
    /// Declared tools whose host inference found no endpoint for.
    pub tools_not_found: Vec<String>,
}

#[derive(Clone, Debug)]
struct Op {
    name: String,
    route: Option<(String, String)>,
    mcp: Option<String>,
    effect: String,
    intent: Option<Vec<String>>,
    /// The declaration says the operation has no business identity (`intent_unsupported`).
    no_identity: bool,
    idem: Option<String>,
}

fn norm_path(p: &str) -> String {
    p.split('/').map(|s| if s.starts_with('{') || s.starts_with(':') { "{}" } else { s }).collect::<Vec<_>>().join("/")
}

fn ops_of(text: &str) -> BTreeMap<String, (String, Vec<Op>)> {
    // host -> (tool id, ops)
    let mut out = BTreeMap::new();
    let Ok(t) = toml::from_str::<toml::Table>(text) else { return out };
    for tool in t.get("tool").and_then(|v| v.as_array()).into_iter().flatten() {
        let id = tool.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut ops = vec![];
        for o in tool.get("operation").and_then(|v| v.as_array()).into_iter().flatten() {
            let s = |k: &str| o.get(k).and_then(|v| v.as_str()).map(String::from);
            let reads = o.get("lists").is_some() || o.get("gets").is_some();
            let effect = s("effect_class").unwrap_or_else(|| if reads { "read" } else { "effect" }.into());
            let route = s("http").and_then(|h| h.split_once(' ').map(|(m, p)| (m.to_ascii_uppercase(), norm_path(p))));
            ops.push(Op {
                name: s("name").unwrap_or_default(),
                route,
                mcp: s("mcp"),
                effect,
                intent: o
                    .get("intent_key")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
                no_identity: o.get("intent_unsupported").is_some(),
                idem: s("idempotency_key_header").map(|h| h.to_ascii_lowercase()),
            });
        }
        for h in tool.get("hosts").and_then(|v| v.as_array()).into_iter().flatten().filter_map(|h| h.as_str()) {
            out.insert(h.to_ascii_lowercase(), (id.clone(), ops.clone()));
        }
    }
    out
}

/// Compare declared tool declarations with the tools inference would have produced for the same hosts.
pub fn compare(declared_tools: &str, inferred_tools: &str) -> Diff {
    let d = ops_of(declared_tools);
    let i = ops_of(inferred_tools);
    let mut diff = Diff::default();
    for (host, (tool, dops)) in &d {
        let Some((_, iops)) = i.get(host) else {
            diff.tools_not_found.push(tool.clone());
            continue;
        };
        let mut matched: BTreeSet<usize> = BTreeSet::new();
        for dop in dops {
            let hit = iops.iter().enumerate().find(|(_, o)| {
                (dop.route.is_some() && o.route == dop.route) || (dop.mcp.is_some() && o.mcp == dop.mcp)
            });
            let subject = format!("{tool}.{}", dop.name);
            let Some((k, iop)) = hit else {
                diff.declared_only.push(subject);
                continue;
            };
            matched.insert(k);
            let mut ok = true;
            let mut conflict = |what: &str, a: String, b: String| {
                diff.conflicts.push(Conflict {
                    subject: subject.clone(),
                    what: what.into(),
                    declared: a,
                    inferred: b,
                    kept: "declared".into(),
                });
            };
            // "unknown" is the conservative answer: it is not a disagreement with a declared class, only less certain.
            if dop.effect != iop.effect && iop.effect != "unknown" {
                conflict("effect class", dop.effect.clone(), iop.effect.clone());
                ok = false;
            }
            if dop.effect == "effect" && dop.no_identity && iop.intent.is_some() {
                // A duplicate rule proposed where the declaration says repeats cannot be told from retries:
                // a candidate finding there would contradict the declaration.
                conflict(
                    "whether repeating it is a duplicate",
                    "no identity (repeats cannot be told from retries)".into(),
                    format!("same {} = one request", iop.intent.clone().unwrap_or_default().join(", ")),
                );
                ok = false;
            }
            if dop.effect == "effect"
                && let (Some(a), Some(b)) = (&dop.intent, &iop.intent)
            {
                let (sa, sb): (BTreeSet<_>, BTreeSet<_>) = (a.iter().collect(), b.iter().collect());
                if sa != sb {
                    conflict("what makes two calls the same request", a.join(", "), b.join(", "));
                    ok = false;
                }
            }
            if dop.idem != iop.idem && (dop.idem.is_some() || iop.idem.is_some()) {
                conflict(
                    "idempotency header",
                    dop.idem.clone().unwrap_or_else(|| "none".into()),
                    iop.idem.clone().unwrap_or_else(|| "none".into()),
                );
                ok = false;
            }
            if ok {
                diff.agree.push(subject);
            }
        }
        for (k, o) in iops.iter().enumerate() {
            if !matched.contains(&k) {
                diff.inferred_only.push(format!("{tool}.{}", o.name));
            }
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreements_conflicts_and_extras() {
        let declared = r#"
[[tool]]
id = "payments"
double = "payments"
hosts = ["payments.example"]
account = "a"
[[tool.operation]]
name = "refund"
http = "POST /v1/refunds"
intent_key = ["order_id", "refund_request"]
idempotency_key_header = "Idempotency-Key"
[[tool.operation]]
name = "list"
http = "GET /v1/refunds"
effect_class = "read"
[[tool.operation]]
name = "note"
http = "POST /v1/notes"
intent_unsupported = "a note has no identity"
"#;
        let inferred = r#"
[[tool]]
id = "payments"
double = "http"
hosts = ["payments.example"]
account = "b"
[[tool.operation]]
name = "create_refund"
http = "POST /v1/refunds"
intent_key = ["order_id", "amount", "refund_request"]
[[tool.operation]]
name = "list_refunds"
http = "GET /v1/refunds"
effect_class = "read"
[[tool.operation]]
name = "get_refund"
http = "GET /v1/refunds/{id}"
effect_class = "read"
[[tool.operation]]
name = "create_note"
http = "POST /v1/notes"
intent_key = ["text"]
"#;
        let d = compare(declared, inferred);
        assert_eq!(d.agree, ["payments.list"]);
        assert_eq!(d.conflicts.len(), 3, "{:?}", d.conflicts);
        assert!(d.conflicts.iter().any(|c| c.subject == "payments.note" && c.what.contains("duplicate")));
        assert_eq!(d.inferred_only, ["payments.get_refund"]);
        assert!(d.declared_only.is_empty());
    }
}
