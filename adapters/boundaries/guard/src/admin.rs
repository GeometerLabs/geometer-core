//! The operator port: status, decisions, approvals (approve, deny, revoke,
//! signed notifications), the kill switch, policy rollout and rollback, and
//! resolution of uncertain intents. An agent credential never works here; the
//! approver recorded on an approval is the admin credential's identity.

use crate::engine::Guard;
use crate::store::{Facts, FenceGuard, Writer};
use crate::util::{self, id};
use geo_contracts::*;
use geo_gateway::http::{Request, Response, header, json_response};
use geo_rules::guard as policy;
use serde_json::{Value as J, json};
use std::sync::Arc;

fn err(status: u16, m: impl Into<String>) -> Response {
    json_response(status, &json!({"error": m.into()}))
}

fn j<T: Canon>(v: &T) -> J {
    serde_json::from_slice(&v.encode()).unwrap_or(J::Null)
}

fn query(path: &str, key: &str) -> Option<String> {
    path.split_once('?')?.1.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}=")).map(str::to_string))
}

/// Approval with its expiry made explicit: an approved or pending approval past
/// its deadline reads as expired.
fn approval_view(a: &ApprovalRequest, now: u64) -> J {
    let mut v = j(a);
    if matches!(a.state, ApprovalState::Pending | ApprovalState::Approved) && a.expires_at_ms <= now {
        v["state"] = json!("expired");
    }
    v
}

pub fn handle(g: &Arc<Guard>, req: &Request) -> Response {
    let peer = header(&req.headers, crate::transport::PEER_ADDR).map(str::to_string);
    handle_from(g, req, peer.as_deref())
}

/// `source`: the address the request came from, for the record of a refused sign-in.
pub fn handle_from(g: &Arc<Guard>, req: &Request, source: Option<&str>) -> Response {
    let path = req.path.split('?').next().unwrap_or("").to_string();
    let now = (g.clock)();

    // Signed notification from an approval channel: verified against the
    // approver's secret. Delivery alone is never approval.
    if req.method == "POST" && path == "/admin/notify" {
        return notify(g, req, now);
    }
    let bearer = header(&req.headers, "authorization")
        .and_then(|a| a.strip_prefix("Bearer ").or_else(|| a.strip_prefix("bearer ")))
        .map(str::trim);
    // M4: two kinds of identity work here. An admin operates the Guard; an approver decides held
    // calls and grants exceptions within their roles. One token may be both. An admin credential
    // alone never approves.
    let admin_id = bearer.and_then(|t| g.admin(t));
    let approver = bearer.and_then(|t| g.approver(t));
    if admin_id.is_none() && approver.is_none() {
        g.telemetry.count("geo_guard.admin_sign_in_refused", &[]);
        let who = source.unwrap_or("unknown");
        // One entry a minute per address (the port changes with every connection).
        let ip = who.rsplit_once(':').map_or(who, |(h, _)| h);
        if g.telemetry.allow(ip, now, 60_000) {
            let _ = g.evidence.control(
                "admin_sign_in_refused",
                json!({"source": who, "had_credential": bearer.is_some(), "path": path}),
                now,
            );
        }
        return err(401, "an admin or approver credential is required (agent credentials do not work here)");
    }
    let body: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
    let method = req.method.as_str();
    // Approver routes (an admin who is not an approver is refused with the reason).
    if let Some(r) = approver_routes(g, method, &path, &body, approver.as_ref(), admin_id.as_ref(), now) {
        return r;
    }
    let Some(admin) = admin_id else {
        return err(
            403,
            "this needs an admin credential; an approver credential decides held calls and exceptions only",
        );
    };
    if let Some(r) = directory_routes(g, method, &path, &body, &admin, now) {
        return r;
    }
    match (method, path.as_str()) {
        ("GET", "/admin/status") => json_response(200, &status(g, now)),
        // B13 (ADR-0062): the licence lease this Guard holds and where its shop stands, as Guard sees it.
        ("GET", "/admin/licence") => json_response(200, &g.licence_status()),
        ("GET", "/admin/decisions") => {
            if let Some(raw_after) = query(&req.path, "after_seq") {
                let Ok(after_seq) = raw_after.parse::<u64>() else {
                    return err(400, "after_seq must be a non-negative integer");
                };
                let limit = query(&req.path, "limit")
                    .and_then(|l| l.parse::<usize>().ok())
                    .unwrap_or(500)
                    .clamp(1, 2000);
                match g.store.decisions_after(after_seq, limit) {
                    Ok(page) => json_response(
                        200,
                        &json!({
                            "decisions": page.decisions.iter().map(|(_, d)| j(d)).collect::<Vec<_>>(),
                            "next_after_seq": page.next_after_seq,
                            "has_more": page.has_more,
                        }),
                    ),
                    Err(e) => err(503, e.to_string()),
                }
            } else {
                let n = query(&req.path, "limit").and_then(|l| l.parse().ok()).unwrap_or(50usize).min(500);
                match g.store.decisions(n) {
                    Ok(ds) => json_response(200, &json!({"decisions": ds.iter().map(j).collect::<Vec<_>>()})),
                    Err(e) => err(503, e.to_string()),
                }
            }
        }
        ("GET", "/admin/approvals") => {
            let _ = g.evidence.control("approvals_read", json!({"by": admin.as_str()}), now);
            let state = query(&req.path, "state");
            match g.store.approvals(state.as_deref(), 200) {
                Ok(v) => json_response(
                    200,
                    &json!({"approvals": v.iter().map(|a| approval_view(a, now)).collect::<Vec<_>>()}),
                ),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("GET", "/admin/bypasses") => match g.store.bypasses(100) {
            Ok(v) => json_response(200, &json!({"bypasses": v.iter().map(j).collect::<Vec<_>>()})),
            Err(e) => err(503, e.to_string()),
        },
        ("GET", "/admin/intents") => match g.store.intents("enforce", 100) {
            Ok(v) => json_response(200, &json!({"intents": v.iter().map(j).collect::<Vec<_>>()})),
            Err(e) => err(503, e.to_string()),
        },
        ("POST", p) if p.starts_with("/admin/approvals/") => {
            let rest = &p["/admin/approvals/".len()..];
            let Some((aid, verb)) = rest.rsplit_once('/') else { return err(404, "no such route") };
            let r = match verb {
                // Revoking only takes authority away, so an admin may do it.
                "revoke" => g.store.revoke(aid, &admin, now),
                _ => return err(404, "no such route"),
            };
            match r {
                Ok(Ok(a)) => {
                    if let Err(m) = g.evidence.approval(&a) {
                        g.evidence_failed("approval", &m);
                    }
                    json_response(200, &approval_view(&a, now))
                }
                Ok(Err(m)) => err(409, m),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", "/admin/kill") => {
            let on = body["on"].as_bool().unwrap_or(true);
            match g.store.set_kill(on, body["reason"].as_str().unwrap_or(""), now) {
                Ok(gn) => {
                    let _ = g.evidence.control(
                        "kill_switch",
                        json!({"on": on, "reason": body["reason"].as_str().unwrap_or(""), "admin": admin.as_str()}),
                        now,
                    );
                    json_response(
                        200,
                        &json!({"kill_switch": on, "generation": gn.to_string(), "note": "new calls are fenced; effects already sent are not undone and are reported under in_flight until settled"}),
                    )
                }
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", "/admin/policy") => {
            let bytes = match &body["bundle"] {
                J::String(s) => s.clone().into_bytes(),
                J::Object(_) => serde_json::to_vec(&body["bundle"]).unwrap_or_default(),
                _ => return err(400, "bundle (the policy bundle JSON) is required"),
            };
            match g.load_bundle_bytes(&bytes, "rollout", body["digest"].as_str(), false) {
                Ok((gn, d)) => json_response(
                    200,
                    &json!({"active": d.as_str(), "generation": gn.to_string(), "note": "calls evaluated under the previous policy are fenced before dispatch"}),
                ),
                Err(e) => err(409, e),
            }
        }
        ("POST", "/admin/policy/rollback") => rollback(g, &body, now),
        ("POST", "/admin/intents/resolve") => resolve_intent(g, &body, &admin, now),
        // M5: a backup of the store and its evidence, taken while running and checked with geo-verify.
        ("POST", "/admin/backup") => {
            let Some(to) = body["to"].as_str() else { return err(400, "to (an empty folder) is required") };
            let _ = g.evidence.control("export_requested", json!({"by": admin.as_str(), "kind": "backup"}), now);
            match g.backup_now(std::path::Path::new(to)) {
                Ok(m) => json_response(200, &m),
                Err(e) => err(409, e),
            }
        }
        // M3: settle uncertain and acknowledged effects from the provider's own records now (the
        // same pass the background thread runs); it never sends a call again.
        // Slice 4: read the configuration file again; credentials, secrets, approvers, timeouts and certificates
        // change at once, anything else is reported as needing a rolling restart.
        ("POST", "/admin/reload") => match g.reload_from_file() {
            Ok(r) => {
                let _ = g.evidence.control("reload_requested", json!({"by": admin.as_str()}), now);
                json_response(200, &r.to_json())
            }
            Err(e) => err(409, e),
        },
        ("POST", "/admin/reconcile") => json_response(200, &g.reconcile_once().to_json()),
        // M3: tool-definition pins and their review.
        ("GET", "/admin/tool-pins") => match g.store.tool_pins() {
            Ok(v) => {
                let pins: Vec<J> = v
                    .iter()
                    .map(|p| {
                        let mut o = j(p);
                        o["definition"] = g.store.tool_def(&p.digest).ok().flatten().unwrap_or(J::Null);
                        if let Some(d) = &p.pending {
                            o["changed_definition"] = g.store.tool_def(d).ok().flatten().unwrap_or(J::Null);
                        }
                        o
                    })
                    .collect();
                json_response(
                    200,
                    &json!({"pins": pins, "unreadable_list": g.store.tool_list_unverified().unwrap_or(false)}),
                )
            }
            Err(e) => err(503, e.to_string()),
        },
        ("POST", "/admin/tool-pins/review") => {
            let (Some(name), Some(accept)) = (body["name"].as_str(), body["accept"].as_bool()) else {
                return err(400, "name and accept (true: use the new definition; false: keep refusing) are required");
            };
            match g.store.review_pin(name, accept, &admin, now) {
                Ok(Ok(p)) => {
                    let _ = g.evidence.control(
                        "tool_definition_reviewed",
                        json!({"tool": name, "accepted": accept, "reviewer": admin.as_str(), "digest": p.digest.as_str()}),
                        now,
                    );
                    json_response(200, &j(&p))
                }
                Ok(Err(m)) => err(404, m),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("GET", "/admin/provider-events") => match g.store.provider_events(100) {
            Ok(v) => json_response(200, &json!({"events": v})),
            Err(e) => err(503, e.to_string()),
        },
        // ADR-0072: durable multi-dimensional AuthorityLeases (register / attenuate / list / revoke).
        ("GET", "/admin/leases") => match g.store.authority_leases() {
            Ok(leases) => json_response(200, &json!({"leases": leases.iter().map(j).collect::<Vec<_>>()})),
            Err(e) => err(503, e.to_string()),
        },
        ("POST", "/admin/leases") => {
            let raw = serde_json::to_vec(&body).unwrap_or_default();
            let lease = match AuthorityLease::decode(&raw) {
                Ok(l) => l,
                Err(e) => return err(400, format!("invalid AuthorityLease JSON: {e}")),
            };
            match g.store.register_authority_lease(&lease, now) {
                Ok(Ok(())) => {
                    let _ = g.evidence.control(
                        "authority_lease_registered",
                        json!({"lease_id": lease.id.as_str(), "parent_lease": lease.parent_lease.as_ref().map(|p| p.as_str()), "by": admin.as_str()}),
                        now,
                    );
                    json_response(200, &j(&lease))
                }
                Ok(Err(why)) => err(409, why),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", p) if p.starts_with("/admin/leases/") && p.ends_with("/revoke") => {
            let lid = p["/admin/leases/".len()..].trim_end_matches("/revoke");
            match g.store.revoke_authority_lease(lid, now) {
                Ok(Ok(revoked)) => {
                    let _ = g.evidence.control(
                        "authority_lease_revoked",
                        json!({"lease_id": revoked.id.as_str(), "by": admin.as_str(), "at_ms": now.to_string()}),
                        now,
                    );
                    json_response(200, &j(&revoked))
                }
                Ok(Err(why)) => err(404, why),
                Err(e) => err(503, e.to_string()),
            }
        }
        // ADR-0072: durable category-scoped circuit breakers (partial authority revocation).
        ("GET", "/admin/categories") => match g.store.category_revocations() {
            Ok(cats) => json_response(200, &json!({"categories": cats.iter().map(j).collect::<Vec<_>>()})),
            Err(e) => err(503, e.to_string()),
        },
        ("POST", "/admin/categories/revoke") => {
            let Some(category) = body["category"].as_str().filter(|s| !s.trim().is_empty()) else {
                return err(400, "category (non-empty string) is required");
            };
            let revoked = body["revoked"].as_bool().unwrap_or(true);
            let reason = body["reason"].as_str().unwrap_or("operator circuit breaker").to_string();
            let operations: Vec<String> = body["operations"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let event = CategoryRevocation {
                category: category.to_string(),
                revoked,
                reason,
                by: admin.clone(),
                at_ms: now,
                operations,
            };
            if let Err(e) = g.store.set_category_revocation(&event) {
                return err(503, e.to_string());
            }
            g.primitives
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_category_revocation(event.clone());
            let _ = g.evidence.control("category_revocation", j(&event), now);
            json_response(200, &j(&event))
        }
        _ => err(404, "no such route"),
    }
}

fn rollback(g: &Arc<Guard>, body: &J, now: u64) -> Response {
    let Ok(Some(active)) = g.store.active() else { return err(409, "no active policy") };
    let hist = match g.store.history() {
        Ok(h) => h,
        Err(e) => return err(503, e.to_string()),
    };
    let target = match body["digest"].as_str() {
        Some(d) => hist.iter().find(|(x, _, _)| x.as_str() == d).map(|(x, _, _)| x.clone()),
        None => {
            hist.iter().find(|(x, v, _)| *x != active.digest && *v < active.bundle.version).map(|(x, _, _)| x.clone())
        }
    };
    let Some(target) = target else { return err(409, "there is no earlier policy to return to") };
    let bytes = match g.store_bundle_bytes(&target) {
        Some(b) => b,
        None => return err(409, "the earlier policy is not stored"),
    };
    match g.load_bundle_bytes(&bytes, "rollback", Some(target.as_str()), false) {
        Ok((gn, d)) => {
            json_response(200, &json!({"active": d.as_str(), "generation": gn.to_string(), "at_ms": now.to_string()}))
        }
        Err(e) => err(409, e),
    }
}

fn resolve_intent(g: &Arc<Guard>, body: &J, admin: &Id, now: u64) -> Response {
    let (Some(intent), Some(how)) = (body["intent"].as_str(), body["resolution"].as_str()) else {
        return err(400, "intent and resolution (happened | did_not_happen) are required");
    };
    let (Ok(intent), tenant) = (Id::new(intent), id(g.cfg().tenant.clone())) else { return err(400, "bad intent id") };
    let Ok(Some(row)) = g.store.intent("enforce", &tenant, &intent) else { return err(404, "no such intent") };
    let (to, res) = if how == "happened" {
        (IntentState::Reconciled, ReservationState::Committed)
    } else if how == "did_not_happen" {
        (IntentState::RejectedWithoutEffect, ReservationState::Released)
    } else {
        return err(400, "resolution is happened or did_not_happen");
    };
    // Who settled it, on the intent itself: "done" here rests on a named operator's word, not on the provider's record.
    // Only `happened` is final (a reconciled intent never moves again); `did_not_happen` lets the call go again, and
    // the next attempt's own facts must not be mixed with an earlier operator's.
    let confirmed_by = format!("operator:{admin}");
    let facts = if how == "happened" {
        Facts { effect: Some(EffectStatus::Committed), confirmed_by: Some(&confirmed_by), ..Default::default() }
    } else {
        Facts::default()
    };
    match g.store.intent_settle(
        "enforce",
        &tenant,
        &intent,
        &[IntentState::OutcomeUnknown, IntentState::Dispatched],
        to,
        facts,
        &format!("resolved by an operator ({admin}): {how}"),
        None,
        Writer::Operator(row.fence),
        now,
    ) {
        Ok(true) => {
            let _ = g.evidence.control(
                "intent_resolved",
                json!({"intent": intent.as_str(), "operation": row.record.operation, "resolution": how, "by": admin.as_str()}),
                now,
            );
            let _ = g.store.settle_reservations(
                row.record.decision.as_str(),
                res,
                Some(FenceGuard {
                    ns: "enforce",
                    tenant: &tenant,
                    intent: &intent,
                    by: Writer::Operator(row.fence),
                    now_ms: now,
                }),
            );
            json_response(200, &json!({"intent": intent.as_str(), "state": to.as_str()}))
        }
        Ok(false) => {
            err(409, format!("the intent is {}: only an uncertain intent can be resolved", row.record.state.as_str()))
        }
        Err(e) => err(503, e.to_string()),
    }
}

/// Routes an approver uses (M4). `None`: not one of them.
fn approver_routes(
    g: &Arc<Guard>,
    method: &str,
    path: &str,
    body: &J,
    approver: Option<&Approver>,
    admin: Option<&Id>,
    now: u64,
) -> Option<Response> {
    let no_authority = || {
        err(403, "an admin credential alone never approves: approving needs an approver whose role covers this call")
    };
    let answer = |r: Result<ApprovalRequest, (u16, String)>| match r {
        Ok(a) => json_response(200, &approval_view(&a, now)),
        Err((c, m)) => err(c, m),
    };
    Some(match (method, path) {
        ("GET", "/admin/reviews") => {
            let _ =
                g.evidence.control("approvals_read", json!({"by": approver.map(|a| a.id.as_str().to_string())}), now);
            json_response(200, &g.reviews(approver))
        }
        ("GET", p) if p.starts_with("/admin/approvals/") && p.ends_with("/challenge") => {
            let aid = p["/admin/approvals/".len()..].trim_end_matches("/challenge");
            match g.store.approval(aid) {
                Ok(Some(a)) => {
                    let rp_id = g
                        .cfg()
                        .primitives
                        .hardware_approval
                        .as_ref()
                        .and_then(|c| c.rp_id.clone());
                    json_response(200, &crate::primitives::approval_challenge_json(&a, rp_id.as_deref(), None))
                }
                Ok(None) => err(404, format!("no approval {aid}")),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", p) if p.starts_with("/admin/approvals/") && (p.ends_with("/approve") || p.ends_with("/deny")) => {
            let rest = &p["/admin/approvals/".len()..];
            let (aid, verb) = rest.rsplit_once('/')?;
            let Some(ap) = approver else { return Some(no_authority()) };
            let hw_assertion = match body.get("hardware_assertion") {
                Some(v) if !v.is_null() => {
                    let raw = serde_json::to_vec(v).unwrap_or_default();
                    match HardwareApprovalAssertion::decode(&raw) {
                        Ok(a) => Some(a),
                        Err(e) => return Some(err(400, format!("invalid hardware_assertion: {e}"))),
                    }
                }
                _ => None,
            };
            answer(g.decide_as_with_hardware(ap, aid, verb == "approve", hw_assertion.as_ref()))
        }
        ("POST", p) if p.starts_with("/admin/approvals/") && p.ends_with("/revoke") && admin.is_none() => {
            let aid = p["/admin/approvals/".len()..].trim_end_matches("/revoke");
            let ap = approver?;
            match g.store.revoke(aid, &ap.id, now) {
                Ok(Ok(a)) => json_response(200, &approval_view(&a, now)),
                Ok(Err(m)) => err(409, m),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("GET", "/admin/exceptions") => match g.store.exceptions() {
            Ok(v) => json_response(
                200,
                &json!({"exceptions": v.iter().map(|e| {
                let mut o = j(e);
                o["active"] = json!(e.revoked_ms.is_none() && e.from_ms <= now && now < e.until_ms);
                o
            }).collect::<Vec<_>>()}),
            ),
            Err(e) => err(503, e.to_string()),
        },
        ("POST", "/admin/exceptions") => {
            let Some(ap) = approver else {
                return Some(err(
                    403,
                    "an exception is granted by an approver whose role covers the rule, not by an admin credential",
                ));
            };
            let (Some(rule), Some(seconds)) = (body["rule"].as_str(), body["seconds"].as_u64()) else {
                return Some(err(400, "rule, seconds and matches are required"));
            };
            let matches = match &body["matches"] {
                J::Object(m) => m
                    .iter()
                    .map(|(k, v)| {
                        (k.clone(), Value::Str(v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())))
                    })
                    .collect(),
                _ => Default::default(),
            };
            let max = body["max_amount"]
                .as_str()
                .map(|s| if s.contains('.') { Value::Dec(s.into()) } else { Value::Int(s.into()) });
            let agent = body["agent"].as_str().map(id);
            match g.grant_exception(ap, rule, matches, agent, max, seconds, body["reason"].as_str().unwrap_or("")) {
                Ok(e) => json_response(200, &j(&e)),
                Err((c, m)) => err(c, m),
            }
        }
        ("POST", p) if p.starts_with("/admin/exceptions/") && p.ends_with("/revoke") => {
            let eid = p["/admin/exceptions/".len()..].trim_end_matches("/revoke");
            let by = approver.map(|a| a.id.clone()).or_else(|| admin.cloned())?;
            match g.store.revoke_exception(eid, &by, now) {
                Ok(Some(e)) => {
                    let _ = g.evidence.control("exception_revoked", json!({"exception": eid, "by": by.as_str()}), now);
                    json_response(200, &j(&e))
                }
                Ok(None) => err(404, format!("no exception {eid}")),
                Err(e) => err(503, e.to_string()),
            }
        }
        _ => return None,
    })
}

fn num(s: &str) -> Value {
    if s.contains('.') { Value::Dec(s.into()) } else { Value::Int(s.into()) }
}

fn strings(v: &J) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// Under `profile = "production"` an approver credential must expire: `ttl_seconds` is required.
fn production_needs_expiry(g: &Arc<Guard>, kind: CredentialKind, ttl: &J) -> Option<Response> {
    (g.cfg().production() && kind == CredentialKind::Approver && ttl.as_u64().is_none_or(|t| t == 0)).then(|| {
        err(
            400,
            "profile = \"production\" refuses an approver credential with no expiry: give ttl_seconds (more than 0)",
        )
    })
}

/// Issue a credential: its token is returned once and stored only as a hash.
fn issue(
    g: &Arc<Guard>,
    kind: CredentialKind,
    subject: &Id,
    ttl: Option<u64>,
    by: &Id,
    note: &str,
    now: u64,
) -> Result<(GuardCredential, String), String> {
    let token = util::issue_token()?;
    let c = GuardCredential {
        id: id(format!("cred-{}", util::random_hex(6))),
        kind,
        subject: subject.clone(),
        issued_ms: now,
        expires_ms: ttl.map(|t| now.saturating_add(t * 1000)),
        revoked_ms: None,
        issued_by: by.clone(),
        note: note.to_string(),
    };
    g.store.add_credential(&c, &util::sha256_hex(&token)).map_err(|e| e.to_string())?;
    let _ = g.evidence.control("credential_issued", json!({"credential": c.id.as_str(), "kind": kind.as_str(), "subject": subject.as_str(), "expires_ms": c.expires_ms.map(|e| e.to_string()), "by": by.as_str()}), now);
    Ok((c, token))
}

/// The approver directory, credentials and per-agent stops (M4). Admin only.
fn directory_routes(g: &Arc<Guard>, method: &str, path: &str, body: &J, admin: &Id, now: u64) -> Option<Response> {
    Some(match (method, path) {
        ("GET", "/admin/directory") => {
            let creds: Vec<J> = g
                .store
                .credentials()
                .unwrap_or_default()
                .iter()
                .map(|c| {
                    let mut o = j(c);
                    o["valid"] = json!(c.revoked_ms.is_none() && c.expires_ms.is_none_or(|e| now < e));
                    o
                })
                .collect();
            json_response(
                200,
                &json!({
                    "roles": g.store.roles().unwrap_or_default().iter().map(j).collect::<Vec<_>>(),
                    "approvers": g.store.approvers().unwrap_or_default().iter().map(j).collect::<Vec<_>>(),
                    "credentials": creds,
                    "agents": g.cfg().agents.iter().map(|a| json!({"id": a.id, "tenant": a.tenant, "operations": a.operations, "configured_credential": true})).collect::<Vec<_>>(),
                    "stopped_agents": g.store.agent_kills().unwrap_or_default(),
                    "warnings": g.directory_warnings(),
                }),
            )
        }
        ("POST", "/admin/roles") => {
            let Some(rid) = body["id"].as_str() else { return Some(err(400, "id is required")) };
            let role = ApproverRole {
                id: id(rid),
                tools: strings(&body["tools"]),
                operations: strings(&body["operations"]),
                rules: strings(&body["rules"]),
                tenants: strings(&body["tenants"]),
                max_amount: body["max_amount"].as_str().map(num),
                amount_unit: body["amount_unit"].as_str().map(str::to_string),
                escalate_after_seconds: body["escalate_after_seconds"].as_u64(),
                escalates_to: body["escalates_to"].as_str().map(id),
                approvals_needed: None,
            };
            // B37: how many different holders must approve (1 to MAX_APPROVALS; 1 is kept as absent).
            let role = match &body["approvals_needed"] {
                J::Null => role,
                n => match n.as_u64().filter(|n| (1..=crate::config::MAX_APPROVALS as u64).contains(n)) {
                    Some(n) => {
                        ApproverRole { approvals_needed: crate::config::approvals_needed(Some(n as u32)), ..role }
                    }
                    None => {
                        return Some(err(
                            400,
                            format!(
                                "approvals_needed is how many different people must approve, a whole number from 1 to {}",
                                crate::config::MAX_APPROVALS
                            ),
                        ));
                    }
                },
            };
            if let Some(to) = &role.escalates_to
                && !g.store.roles().unwrap_or_default().iter().any(|r| &r.id == to)
            {
                return Some(err(
                    400,
                    format!("role {to} does not exist: create it first, so escalation has somewhere to go"),
                ));
            }
            if let (Some(after), Ok(Some(a))) = (role.escalate_after_seconds, g.store.active())
                && after >= a.bundle.approval_ttl_seconds
            {
                return Some(err(
                    400,
                    format!(
                        "escalating after {after} s can never happen: a request expires after {} s",
                        a.bundle.approval_ttl_seconds
                    ),
                ));
            }
            match g.store.put_role(&role, "admin") {
                Ok(()) => {
                    let _ = g.evidence.control(
                        "role_set",
                        json!({"role": String::from_utf8_lossy(&role.encode()), "by": admin.as_str()}),
                        now,
                    );
                    json_response(200, &j(&role))
                }
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", "/admin/approvers") => {
            let Some(aid) = body["id"].as_str() else { return Some(err(400, "id is required")) };
            if let Some(r) = production_needs_expiry(g, CredentialKind::Approver, &body["ttl_seconds"]) {
                return Some(r);
            }
            let ap = Approver {
                id: id(aid),
                roles: strings(&body["roles"]).into_iter().map(id).collect(),
                created_ms: now,
                created_by: admin.clone(),
                disabled_ms: None,
                note: body["note"].as_str().unwrap_or("").to_string(),
            };
            let known = g.store.roles().unwrap_or_default();
            if let Some(missing) = ap.roles.iter().find(|r| !known.iter().any(|k| &k.id == *r)) {
                return Some(err(400, format!("role {missing} does not exist")));
            }
            if let Err(e) = g.store.put_approver(&ap, "admin") {
                return Some(err(503, e.to_string()));
            }
            match issue(
                g,
                CredentialKind::Approver,
                &ap.id,
                body["ttl_seconds"].as_u64(),
                admin,
                "approver credential",
                now,
            ) {
                Ok((c, token)) => json_response(
                    200,
                    &json!({"approver": j(&ap), "credential": j(&c), "token": token,
                        "note": "the token is shown once: give it to this person; the Guard keeps only its hash"}),
                ),
                Err(e) => err(503, e),
            }
        }
        ("POST", p) if p.starts_with("/admin/approvers/") && p.ends_with("/disable") => {
            let aid = p["/admin/approvers/".len()..].trim_end_matches("/disable");
            match g.store.disable_approver(aid, now) {
                Ok(Some(a)) => {
                    let _ = g.evidence.control("approver_removed", json!({"approver": aid, "by": admin.as_str()}), now);
                    json_response(200, &j(&a))
                }
                Ok(None) => err(404, format!("no approver {aid}")),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", "/admin/credentials") => {
            let (Some(kind), Some(subject)) =
                (body["kind"].as_str().and_then(CredentialKind::parse), body["subject"].as_str())
            else {
                return Some(err(400, "kind (agent | admin | approver) and subject are required"));
            };
            if let Some(r) = production_needs_expiry(g, kind, &body["ttl_seconds"]) {
                return Some(r);
            }
            let ok = match kind {
                CredentialKind::Agent => g.cfg().agents.iter().any(|a| a.id == subject),
                CredentialKind::Approver => {
                    g.store.approver(subject).ok().flatten().is_some_and(|a| a.disabled_ms.is_none())
                }
                CredentialKind::Admin => true,
            };
            if !ok {
                return Some(err(400, format!("no {} {subject} to issue a credential for", kind.as_str())));
            }
            match issue(
                g,
                kind,
                &id(subject),
                body["ttl_seconds"].as_u64(),
                admin,
                body["note"].as_str().unwrap_or(""),
                now,
            ) {
                Ok((c, token)) => json_response(
                    200,
                    &json!({"credential": j(&c), "token": token, "note": "the token is shown once; the Guard keeps only its hash"}),
                ),
                Err(e) => err(503, e),
            }
        }
        // M5: rotation without downtime. A configured credential is retired (now or after an overlap)
        // once its replacement works; an issued one may be ended after an overlap too.
        ("POST", "/admin/credentials/retire-static") => {
            let (Some(kind), Some(subject)) = (body["kind"].as_str(), body["subject"].as_str()) else {
                return Some(err(400, "kind (admin | agent) and subject are required"));
            };
            let hash = match kind {
                "admin" => g.cfg().admins.iter().find(|a| a.id == subject).map(|a| a.token_sha256.clone()),
                "agent" => g.cfg().agents.iter().find(|a| a.id == subject).map(|a| a.token_sha256.clone()),
                _ => return Some(err(400, "kind is admin or agent")),
            };
            let Some(hash) = hash else { return Some(err(404, format!("no configured {kind} {subject}"))) };
            let at = now.saturating_add(body["after_seconds"].as_u64().unwrap_or(0) * 1000);
            match g.store.retire_static(kind, subject, &hash, at) {
                Ok(()) => {
                    let _ = g.evidence.control(
                        "credential_retired",
                        json!({"kind": kind, "subject": subject, "at_ms": at.to_string(), "by": admin.as_str()}),
                        now,
                    );
                    json_response(
                        200,
                        &json!({"kind": kind, "subject": subject, "stops_working_at_ms": at.to_string()}),
                    )
                }
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", p) if p.starts_with("/admin/credentials/") && p.ends_with("/revoke") => {
            let cid = p["/admin/credentials/".len()..].trim_end_matches("/revoke");
            if let Some(after) = body["after_seconds"].as_u64().filter(|a| *a > 0) {
                let at = now.saturating_add(after * 1000);
                return Some(match g.store.expire_credential(cid, at) {
                    Ok(true) => json_response(200, &json!({"credential": cid, "stops_working_at_ms": at.to_string()})),
                    Ok(false) => err(404, format!("no unrevoked credential {cid}")),
                    Err(e) => err(503, e.to_string()),
                });
            }
            match g.store.revoke_credential(cid, now) {
                Ok(true) => {
                    let _ =
                        g.evidence.control("credential_revoked", json!({"credential": cid, "by": admin.as_str()}), now);
                    json_response(200, &json!({"credential": cid, "revoked": true}))
                }
                Ok(false) => err(404, format!("no unrevoked credential {cid}")),
                Err(e) => err(503, e.to_string()),
            }
        }
        ("POST", p) if p.starts_with("/admin/agents/") && p.ends_with("/stop") => {
            let agent = p["/admin/agents/".len()..].trim_end_matches("/stop");
            if !g.cfg().agents.iter().any(|a| a.id == agent) {
                return Some(err(404, format!("no agent {agent}")));
            }
            let on = body["on"].as_bool().unwrap_or(true);
            let reason = body["reason"].as_str().unwrap_or("");
            match g.store.set_agent_kill(agent, on, reason, admin.as_str(), now) {
                Ok(()) => {
                    let _ = g.evidence.control(
                        "agent_stop",
                        json!({"agent": agent, "on": on, "reason": reason, "by": admin.as_str()}),
                        now,
                    );
                    json_response(
                        200,
                        &json!({"agent": agent, "stopped": on,
                        "note": "only this agent's new calls are affected; effects already sent are not undone"}),
                    )
                }
                Err(e) => err(503, e.to_string()),
            }
        }
        _ => return None,
    })
}

fn notify(g: &Arc<Guard>, req: &Request, now: u64) -> Response {
    let body: J = serde_json::from_slice(&req.body).unwrap_or(J::Null);
    let sig = header(&req.headers, "x-geo-signature").unwrap_or("");
    let approver = body["approver"].as_str().unwrap_or("");
    // Unknown approver, missing or wrong signature: forged. Nothing changes.
    let cfg = g.cfg();
    let Some(secret) = cfg.notify_secrets.get(approver) else {
        return err(401, "unknown approver: the notification is not accepted");
    };
    let want = util::hmac_sha256_hex(secret.as_bytes(), &req.body);
    if !util::ct_eq(&want, sig) {
        return err(401, "signature does not verify: the notification is not accepted and no approval changed");
    }
    let (Some(aid), Some(dec)) = (body["approval"].as_str(), body["decision"].as_str()) else {
        return err(400, "approval and decision are required");
    };
    // A signed notification carries its own time; a stale one is a replay.
    // The time is required: an undated one could be replayed for ever.
    let at = match &body["at_ms"] {
        J::String(s) => s.parse::<u64>().ok(),
        J::Number(n) => n.as_u64(),
        _ => None,
    };
    let Some(at) = at else {
        return err(401, "the notification carries no time (at_ms): it is not accepted");
    };
    if now.saturating_sub(at) > 5 * 60_000 {
        return err(401, "the notification is too old: replays are not accepted");
    }
    if at.saturating_sub(now) > 5 * 60_000 {
        return err(401, "the notification is dated in the future: it is not accepted");
    }
    // A nonce, kept for as long as the time check could still accept the notification, so a captured one cannot be
    // sent again inside the window.
    let nonce = body["nonce"].as_str().unwrap_or("");
    if nonce.is_empty() || nonce.len() > 128 {
        return err(401, "the notification carries no nonce (1 to 128 characters): it is not accepted");
    }
    // M4: the signer must be an approver in the directory whose role covers the call (the same
    // authority check as the admin port).
    let Some(ap) = g.store.approver(approver).ok().flatten().filter(|a| a.disabled_ms.is_none()) else {
        return err(
            403,
            format!("{approver} signed the notification but is not an approver in this Guard's directory"),
        );
    };
    let approve = match dec {
        "approve" => true,
        "deny" => false,
        _ => return err(400, "decision is approve or deny"),
    };
    match g.store.use_notify_nonce(approver, nonce, at, now, 11 * 60_000) {
        Ok(true) => {}
        Ok(false) => {
            return err(401, "this notification was already used (its nonce is repeated): replays are not accepted");
        }
        Err(e) => return err(503, e.to_string()),
    }
    match g.decide_as(&ap, aid, approve) {
        Ok(a) => json_response(200, &approval_view(&a, (g.clock)())),
        Err((c, m)) => err(c, m),
    }
}

/// The status the Desktop and `geo guard status` show: what the Guard is
/// doing, under which policy, and where its protection ends.
pub fn status(g: &Arc<Guard>, now: u64) -> J {
    let active = g.store.active().ok().flatten();
    let counts = g.store.counts().unwrap_or_default();
    let (killed, why) = g.store.kill().unwrap_or((false, String::new()));
    let in_flight = g.store.in_flight().unwrap_or_default();
    let policy_j = active.as_ref().map(|a| {
        let cov = policy::coverage(&a.bundle);
        json!({
            "digest": a.digest.as_str(),
            "name": a.bundle.name.as_str(),
            "version": a.bundle.version.to_string(),
            "generation": a.generation.to_string(),
            "ceiling": a.bundle.ceiling.as_str(),
            "valid_until_ms": a.bundle.valid_until_ms.map(|v| v.to_string()),
            "expired": a.bundle.valid_until_ms.is_some_and(|u| now >= u),
            "rules": a.bundle.rules.iter().map(|r| json!({"rule": r.rule.id.as_str(), "activation": r.activation.as_str(), "coordination": r.binding.coordination})).collect::<Vec<_>>(),
            "limits": a.bundle.limits.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
            "fail_policy": a.bundle.fail_policy.iter().map(|f| json!({"operation": f.operation, "cause": f.cause.as_str(), "action": f.action.as_str()})).collect::<Vec<_>>(),
            "stops_before_dispatch": cov.stops_before_dispatch,
            "needs_provider_coordination": cov.needs_provider,
            "unsupported": cov.unsupported,
        })
    });
    let mode = if g.mode == GuardMode::Enforce { "enforce" } else { "shadow" };
    let policy_j = policy_j.map(|mut p| {
        if let Some(a) = &active {
            p["owner"] = json!(a.bundle.owner.as_ref().map(|o| o.as_str()));
            p["effective_from_ms"] = json!(a.bundle.effective_from_ms.map(|v| v.to_string()));
        }
        p
    });
    let free = g.store.free_bytes();
    let skew = g.provider_skew_ms.load(std::sync::atomic::Ordering::SeqCst);
    let mut ops_warnings: Vec<String> = vec![];
    if g.cfg().schema.is_none() {
        ops_warnings.push("This configuration has no schema version (written before versions existed): run geo-guard migrate-config to record it.".into());
    }
    if !g.cfg().literal_secrets.is_empty() {
        ops_warnings.push(format!(
            "A secret is written in plain text in the configuration file ({}): use ${{env:NAME}} or ${{file:/path}} instead.",
            g.cfg().literal_secrets.join(", ")
        ));
    }
    ops_warnings.extend(g.licence_warnings());
    if skew.abs() > 300_000 {
        ops_warnings.push(format!("The provider's clock differs from this machine's by {} s: its timestamps cannot be compared with the Guard's deadlines.", skew.abs() / 1000));
    }
    let floor = g.cfg().min_free_mb.unwrap_or(64);
    if free.is_some_and(|f| f < floor.saturating_mul(4 * 1024 * 1024)) {
        ops_warnings.push(format!(
            "The store's disk is nearly full ({} MB free; below {floor} MB the declared ledger-full policy applies).",
            free.unwrap_or(0) / (1024 * 1024)
        ));
    }
    json!({
        "health": {
            "store_schema": g.store.schema_version().ok(),
            "config_schema": g.cfg().schema.unwrap_or(1),
            "store_filesystem": crate::topology::fs_type(&g.cfg().state),
            "free_mb": free.map(|f| (f / (1024 * 1024)).to_string()),
            "min_free_mb": floor.to_string(),
            "clock_high_water_ms": g.store.clock_high_water().ok().map(|v| v.to_string()),
            "provider_clock_skew_ms": skew.to_string(),
            "warnings": ops_warnings,
            "topology": "one machine: one or more Guard processes sharing one store on this machine's disk",
        },
        "approvals_warnings": g.directory_warnings(),
        "runtime": {"deployment": g.cfg().deployment, "tenant": g.cfg().tenant, "tool": g.cfg().tool, "mode": mode, "listen": g.cfg().listen, "pid": std::process::id().to_string()},
        "stopping": g.stopping.load(std::sync::atomic::Ordering::SeqCst),
        "policy": policy_j,
        "tripwires": g.tripwire_status(),
        "kill_switch": {"on": killed, "reason": why},
        "licence": g.licence_status(),
        "counts": counts,
        "in_flight": in_flight.iter().map(|d| json!({"decision": d.id.as_str(), "operation": d.operation, "principal": d.principal.workload.as_str(), "since_ms": d.at_ms.to_string()})).collect::<Vec<_>>(),
        "boundary": if g.mode == GuardMode::Enforce {
            "Enforcing: calls sent through this Guard are checked before they are sent. Calls that reach the provider some other way (its own credentials, another route, another writer) are not seen and are not stopped."
        } else {
            "Watching only: the original request is always sent once. Nothing is prevented; a would-refuse is a record, not protection. Calls that reach the provider some other way are not seen."
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Admin, Agent, ApproverDecl, Config, Oidc, RoleDecl};
    use base64::Engine as _;
    use ed25519_dalek::Signer as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_guard(tweak: impl FnOnce(&mut Config)) -> (tempfile::TempDir, Arc<Guard>, Arc<AtomicU64>) {
        let dir = tempfile::tempdir().unwrap();
        let spec = json!({
            "schema": 1,
            "tenant": "acme",
            "tool": "payments",
            "name": "test",
            "version": 1,
            "reviewed_by": "owner",
            "routes": [
                {"method": "POST", "path": "/v1/refunds", "operation": "refund"}
            ],
            "rules": [
                {"id": "refund-approval", "kind": "call_bound_approval", "operation": "refund", "amount_field": "amount", "threshold": "50.00"}
            ]
        });
        let bundle = crate::compile::compile(spec.to_string().as_bytes()).unwrap().bundle;
        let bundle_path = dir.path().join("bundle.json");
        std::fs::write(&bundle_path, bundle.encode()).unwrap();

        let clock_ms = Arc::new(AtomicU64::new(1_800_000_000_000));
        let c = clock_ms.clone();
        let mut cfg = Config {
            deployment: "dep-1".into(),
            tenant: "acme".into(),
            tool: "payments".into(),
            mode: "enforce".into(),
            upstream: "127.0.0.1:9".into(),
            state: dir.path().join("state.db"),
            bundle: bundle_path,
            admins: vec![Admin { id: "admin-1".into(), token_sha256: util::sha256_hex("tok-admin") }],
            agents: vec![Agent {
                id: "agent-1".into(),
                token_sha256: util::sha256_hex("tok-agent"),
                tenant: "acme".into(),
                delegated_user: None,
                operations: vec![],
                cert_subject: None,
            }],
            roles: vec![
                RoleDecl {
                    id: "small-approver".into(),
                    tools: vec!["payments".into()],
                    operations: vec!["refund".into()],
                    rules: vec!["*".into()],
                    tenants: vec!["acme".into()],
                    max_amount: Some("100.00".into()),
                    amount_unit: Some("usd".into()),
                    escalate_after_seconds: None,
                    escalates_to: None,
                    approvals_needed: None,
                },
                RoleDecl {
                    id: "big-approver".into(),
                    tools: vec!["payments".into()],
                    operations: vec!["refund".into()],
                    rules: vec!["*".into()],
                    tenants: vec!["acme".into()],
                    max_amount: None,
                    amount_unit: None,
                    escalate_after_seconds: None,
                    escalates_to: None,
                    approvals_needed: None,
                },
            ],
            approvers: vec![
                ApproverDecl { id: "alice@example.com".into(), token_sha256: None, roles: vec!["small-approver".into()] },
                ApproverDecl { id: "bob@example.com".into(), token_sha256: None, roles: vec!["big-approver".into()] },
                ApproverDecl { id: "mgr-notify".into(), token_sha256: None, roles: vec!["big-approver".into()] },
            ],
            notify_secrets: [("mgr-notify".into(), "secret-mgr".into())].into(),
            ..Default::default()
        };
        tweak(&mut cfg);
        let g = Guard::new(cfg, Arc::new(move || c.load(Ordering::SeqCst)), None).unwrap();
        (dir, g, clock_ms)
    }

    fn make_decision(idx: u64, at_ms: u64) -> GuardDecision {
        GuardDecision {
            id: id(format!("gd-{idx:04}")),
            context: ExecutionContext::ProductionSession {
                session: id("s-1"),
                tenant: id("acme"),
                deployment: id("dep-1"),
                policy_generation: 1,
            },
            mode: GuardMode::Enforce,
            principal: PrincipalContext {
                workload: id("agent-1"),
                delegated_user: None,
                tenant: Some(id("acme")),
                issuer: None,
                scopes: vec![],
                authentication: Authentication::GatewayVerified,
            },
            tool: id("payments"),
            operation: "refund".into(),
            call: Digest::of(format!("call-{idx}").as_bytes()),
            arguments: Default::default(),
            policy: Digest::of(b"pol"),
            policy_version: 1,
            evaluations: vec![],
            evidence_age_ms: None,
            freshness_ms: None,
            outcome: GuardOutcome::Allow,
            enforced: true,
            dispatched: true,
            prevented: false,
            fail_cause: None,
            fail_action: None,
            approval: None,
            reservations: vec![],
            reasons: vec!["ok".into()],
            at_ms,
        }
    }

    fn admin_req(method: &str, path: &str, token: &str, body: Option<J>) -> Request {
        let mut headers = vec![("Authorization".into(), format!("Bearer {token}"))];
        let body = match body {
            Some(v) => {
                headers.push(("Content-Type".into(), "application/json".into()));
                v.to_string().into_bytes()
            }
            None => vec![],
        };
        Request { method: method.into(), path: path.into(), headers, body }
    }

    #[test]
    fn cursor_pagination_reads_every_decision_with_zero_gaps_or_duplicates_and_preserves_legacy_api() {
        let (_dir, g, _) = test_guard(|_| {});
        for i in 1..=15u64 {
            g.store.save_decision(&make_decision(i, 1_800_000_000_000 + i), true, Some(200)).unwrap();
        }

        // Legacy endpoint (no after_seq) stays backward-compatible.
        let legacy = handle_from(&g, &admin_req("GET", "/admin/decisions?limit=5", "tok-admin", None), None);
        assert_eq!(legacy.status, 200);
        let lv: J = serde_json::from_slice(&legacy.body).unwrap();
        assert_eq!(lv["decisions"].as_array().unwrap().len(), 5);
        assert!(lv.get("next_after_seq").is_none() && lv.get("has_more").is_none());

        // Cursor pagination across 15 decisions with limit=4 (4+4+4+3 = 15, zero gaps, zero duplicates).
        let mut after = 0u64;
        let mut collected = vec![];
        let mut pages = 0;
        loop {
            pages += 1;
            let r = handle_from(
                &g,
                &admin_req("GET", &format!("/admin/decisions?after_seq={after}&limit=4"), "tok-admin", None),
                None,
            );
            assert_eq!(r.status, 200);
            let v: J = serde_json::from_slice(&r.body).unwrap();
            let ds = v["decisions"].as_array().unwrap();
            for d in ds {
                collected.push(d["id"].as_str().unwrap().to_string());
            }
            after = v["next_after_seq"].as_u64().unwrap();
            if !v["has_more"].as_bool().unwrap() {
                break;
            }
            assert!(pages <= 10, "pagination did not terminate");
        }
        assert_eq!(pages, 4);
        let want: Vec<String> = (1..=15).map(|i| format!("gd-{i:04}")).collect();
        assert_eq!(collected, want);

        // Next poll at the tip returns empty with unchanged cursor.
        let tip = handle_from(
            &g,
            &admin_req("GET", &format!("/admin/decisions?after_seq={after}&limit=4"), "tok-admin", None),
            None,
        );
        let tv: J = serde_json::from_slice(&tip.body).unwrap();
        assert!(tv["decisions"].as_array().unwrap().is_empty());
        assert_eq!(tv["has_more"], false);
        assert_eq!(tv["next_after_seq"], after);

        // Invalid after_seq returns 400.
        let bad = handle_from(&g, &admin_req("GET", "/admin/decisions?after_seq=notanumber", "tok-admin", None), None);
        assert_eq!(bad.status, 400);

        // Verify >500 decisions paginate cleanly with zero gaps (no 500-entry record_gap).
        for i in 16..=525u64 {
            g.store.save_decision(&make_decision(i, 1_800_000_000_000 + i), true, Some(200)).unwrap();
        }
        let mut cursor = 0u64;
        let mut seen = std::collections::BTreeSet::new();
        let mut total = 0usize;
        loop {
            let r = handle_from(
                &g,
                &admin_req("GET", &format!("/admin/decisions?after_seq={cursor}&limit=200"), "tok-admin", None),
                None,
            );
            assert_eq!(r.status, 200);
            let v: J = serde_json::from_slice(&r.body).unwrap();
            for d in v["decisions"].as_array().unwrap() {
                let id_s = d["id"].as_str().unwrap().to_string();
                assert!(seen.insert(id_s), "duplicate decision returned");
                total += 1;
            }
            cursor = v["next_after_seq"].as_u64().unwrap();
            if !v["has_more"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(total, 525);
    }

    #[test]
    fn oidc_jwt_approver_enforces_directory_and_role_coverage() {
        let sk = ed25519_dalek::SigningKey::from_bytes(&[0x33u8; 32]);
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let jwks = json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": "k1", "x": b.encode(sk.verifying_key().to_bytes())}]}).to_string();
        let (_dir, g, clock) = test_guard(|c| {
            c.oidc = Some(Oidc {
                issuer: "https://idp.example.com".into(),
                audience: "geo-guard".into(),
                jwks_json: Some(jwks),
                claim: Some("email".into()),
                ..Default::default()
            });
        });
        let now_s = clock.load(Ordering::SeqCst) / 1000;
        let jwt_for = |email: &str, exp: u64| {
            let head = b.encode(br#"{"alg":"EdDSA","typ":"JWT","kid":"k1"}"#);
            let body = b.encode(
                json!({"iss": "https://idp.example.com", "aud": "geo-guard", "email": email, "email_verified": true, "exp": exp})
                    .to_string()
                    .as_bytes(),
            );
            let input = format!("{head}.{body}");
            let sig = b.encode(sk.sign(input.as_bytes()).to_bytes());
            format!("{input}.{sig}")
        };

        // Hold a large refund (250.00 > alice's 100.00 cap, covered by bob).
        let agent_req = Request {
            method: "POST".into(),
            path: "/v1/refunds".into(),
            headers: vec![
                ("Authorization".into(), "Bearer tok-agent".into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: json!({"amount": "250.00"}).to_string().into_bytes(),
        };
        let held = g.handle(&agent_req);
        assert_eq!(held.status, 202);
        let aid = serde_json::from_slice::<J>(&held.body).unwrap()["guard"]["detail"]["approval"]
            .as_str()
            .unwrap()
            .to_string();

        // Unknown subject with valid JWT is rejected (401).
        let r = handle_from(
            &g,
            &admin_req("POST", &format!("/admin/approvals/{aid}/approve"), &jwt_for("stranger@example.com", now_s + 300), Some(json!({}))),
            None,
        );
        assert_eq!(r.status, 401);

        // Expired JWT is rejected (401).
        let r = handle_from(
            &g,
            &admin_req("POST", &format!("/admin/approvals/{aid}/approve"), &jwt_for("bob@example.com", now_s - 120), Some(json!({}))),
            None,
        );
        assert_eq!(r.status, 401);

        // Alice is in the directory, but her role ceiling (100.00) does not cover 250.00 -> 403!
        let r = handle_from(
            &g,
            &admin_req("POST", &format!("/admin/approvals/{aid}/approve"), &jwt_for("alice@example.com", now_s + 300), Some(json!({}))),
            None,
        );
        assert_eq!(r.status, 403, "{}", String::from_utf8_lossy(&r.body));

        // Bob is in the directory and his role covers 250.00 -> 200 Approved!
        let r = handle_from(
            &g,
            &admin_req("POST", &format!("/admin/approvals/{aid}/approve"), &jwt_for("bob@example.com", now_s + 300), Some(json!({}))),
            None,
        );
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        let ap = g.store.approval(&aid).unwrap().unwrap();
        assert_eq!(ap.state, ApprovalState::Approved);
        assert_eq!(ap.approver.unwrap().as_str(), "bob@example.com");
    }

    #[test]
    fn notify_replay_defense_rejects_undated_stale_and_replayed_nonces() {
        let (_dir, g, clock) = test_guard(|_| {});
        let hold_one = |amt: &str| {
            let req = Request {
                method: "POST".into(),
                path: "/v1/refunds".into(),
                headers: vec![
                    ("Authorization".into(), "Bearer tok-agent".into()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: json!({"amount": amt}).to_string().into_bytes(),
            };
            let r = g.handle(&req);
            assert_eq!(r.status, 202);
            serde_json::from_slice::<J>(&r.body).unwrap()["guard"]["detail"]["approval"].as_str().unwrap().to_string()
        };
        let a1 = hold_one("250.00");
        let a2 = hold_one("260.00");
        let now = clock.load(Ordering::SeqCst);

        let send_notify = |payload: J| {
            let raw = payload.to_string().into_bytes();
            let sig = util::hmac_sha256_hex(b"secret-mgr", &raw);
            let req = Request {
                method: "POST".into(),
                path: "/admin/notify".into(),
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("X-Geo-Signature".into(), sig),
                ],
                body: raw,
            };
            handle_from(&g, &req, None)
        };

        // Undated -> refused.
        assert_eq!(send_notify(json!({"approval": a1, "decision": "approve", "approver": "mgr-notify", "nonce": "n0"})).status, 401);
        // Stale (>5 min) -> refused.
        assert_eq!(send_notify(json!({"approval": a1, "decision": "approve", "approver": "mgr-notify", "at_ms": now - 6 * 60_000, "nonce": "n1"})).status, 401);
        // Missing nonce -> refused.
        assert_eq!(send_notify(json!({"approval": a1, "decision": "approve", "approver": "mgr-notify", "at_ms": now})).status, 401);
        // Valid -> approved.
        assert_eq!(send_notify(json!({"approval": a1, "decision": "approve", "approver": "mgr-notify", "at_ms": now, "nonce": "nonce-once"})).status, 200);
        // Replayed nonce on a different approval -> refused!
        let replay = send_notify(json!({"approval": a2, "decision": "approve", "approver": "mgr-notify", "at_ms": now, "nonce": "nonce-once"}));
        assert_eq!(replay.status, 401);
        assert!(String::from_utf8_lossy(&replay.body).contains("already used"));
        assert_eq!(g.store.approval(&a2).unwrap().unwrap().state, ApprovalState::Pending);
    }
}
