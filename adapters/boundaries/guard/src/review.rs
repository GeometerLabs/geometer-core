//! The review side of the Guard (M4, ADR-0040): deciding held calls with an approver's authority,
//! time-based escalation, the review queue, and policy exceptions.

use crate::authority::{self, Subject};
use crate::engine::Guard;
use crate::util::{self, id};
use geo_contracts::*;
use serde_json::{Value as J, json};

fn subject(a: &ApprovalRequest) -> Subject<'_> {
    Subject {
        tenant: a.tenant.as_str(),
        tool: a.tool.as_str(),
        operation: &a.operation,
        rule: a.rule.as_ref().map(|r| r.as_str()),
        amount: a.amount.as_ref(),
    }
}

/// Whether `approver` may decide request `a` now: none of the people who asked for the call (B37), and then the role
/// check of M4 ([`authority::may_decide`]). For a request that names nobody this is exactly the M4 check.
fn may_decide(approver: &Approver, roles: &[ApproverRole], a: &ApprovalRequest, chain: &[Id]) -> Result<Id, String> {
    if a.requested_by.as_ref().is_some_and(|r| r.contains(&approver.id)) {
        return Err(format!(
            "{} asked for this call, so may not approve or deny it (an admin may revoke it)",
            approver.id
        ));
    }
    authority::may_decide(approver, roles, &subject(a), chain, a.role.as_ref())
}

/// [`may_decide`], and not someone who has already answered it (B37: each approver decides once). What the review
/// queue shows; a second answer sent anyway is refused by the store with what that approver answered.
fn may_still_decide(
    approver: &Approver,
    roles: &[ApproverRole],
    a: &ApprovalRequest,
    chain: &[Id],
) -> Result<Id, String> {
    if let Some(v) = a.votes.as_ref().and_then(|v| v.iter().find(|x| x.approver == approver.id)) {
        return Err(format!(
            "{} has already {} it: each approver decides once",
            approver.id,
            if v.approve { "approved" } else { "denied" }
        ));
    }
    may_decide(approver, roles, a, chain)
}

impl Guard {
    /// Approve or deny a pending request as `approver`, only if one of their roles covers the call
    /// and the request is (by now) assigned to that role or escalated to it. B37: an approver the agent named as
    /// asking for the call may not decide it, and a request that needs several approvals records this approver's
    /// vote (approved once enough different approvers approve; denied by any one deny).
    pub fn decide_as(
        &self,
        approver: &Approver,
        approval: &str,
        approve: bool,
    ) -> Result<ApprovalRequest, (u16, String)> {
        self.decide_as_with_hardware(approver, approval, approve, None)
    }

    /// Approve or deny a pending request as `approver`, optionally verifying a call-bound
    /// cryptographic [`HardwareApprovalAssertion`] (WebAuthn/Passkey ES256 or Ed25519, or
    /// hardware Ed25519 key; ADR-0072). When `[primitives.hardware_approval] required = true`,
    /// approving without a valid hardware assertion is refused with HTTP `403`.
    pub fn decide_as_with_hardware(
        &self,
        approver: &Approver,
        approval: &str,
        approve: bool,
        hardware_assertion: Option<&HardwareApprovalAssertion>,
    ) -> Result<ApprovalRequest, (u16, String)> {
        let now = (self.clock)();
        let a = match self.store.approval(approval) {
            Ok(Some(a)) => a,
            Ok(None) => return Err((404, format!("no approval {approval}"))),
            Err(e) => return Err((503, e.to_string())),
        };
        if a.state == ApprovalState::Pending && a.expires_at_ms > now {
            let roles = self.store.roles().map_err(|e| (503, e.to_string()))?;
            let chain = self.store.approval_chain(approval).map_err(|e| (503, e.to_string()))?;
            let role = match may_decide(approver, &roles, &a, &chain) {
                Ok(r) => r,
                Err(why) => return Err((403, format!("{} may not decide this request: {why}", approver.id))),
            };

            // ADR-0072: verify call-bound hardware approval assertion when required or provided.
            if approve {
                let hw_cfg = self.cfg().primitives.hardware_approval.clone();
                if hw_cfg.as_ref().is_some_and(|c| c.required) && hardware_assertion.is_none() {
                    return Err((
                        403,
                        "this Guard requires a call-bound hardware approval assertion (WebAuthn/Passkey or Ed25519 key): fetch GET /admin/approvals/{id}/challenge first".into(),
                    ));
                }
                if let Some(assertion) = hardware_assertion {
                    let expected = geo_rules::primitives::approval_challenge_digest(
                        &a.tenant,
                        &a.policy,
                        &a.call,
                        None,
                        &a.id,
                        a.expires_at_ms,
                    );
                    if let Err(why) =
                        crate::primitives::verify_hardware_approval_crypto(assertion, &expected, hw_cfg.as_ref())
                    {
                        return Err((403, format!("hardware approval assertion rejected: {why}")));
                    }
                    if let Err(e) = self.store.record_hardware_approval(a.id.as_str(), assertion, now) {
                        return Err((503, format!("cannot persist verified hardware approval: {e}")));
                    }
                    let _ = self.evidence.control(
                        "hardware_approval_verified",
                        json!({
                            "approval": a.id.as_str(),
                            "approver": approver.id.as_str(),
                            "suite": assertion.suite.as_str(),
                            "key_id": assertion.key_id.as_str(),
                            "challenge_digest": expected.as_str(),
                            "user_verified": assertion.user_verified,
                        }),
                        now,
                    );
                }
            }

            if let Some(needed) = a.approvals_needed.filter(|n| *n > 1) {
                let v = ApprovalVote { approver: approver.id.clone(), approve, role: role.clone(), at_ms: now };
                return match self.store.vote(approval, &v, now) {
                    Ok(Ok(after)) => {
                        let given = after.votes.iter().flatten().filter(|x| x.approve).count();
                        let _ = self.evidence.control(
                            "approval_vote",
                            json!({"approval": approval, "approver": approver.id.as_str(), "role": role.as_str(),
                                "decision": if approve { "approve" } else { "deny" }, "approvals": given,
                                "needed": needed, "state": after.state.as_str()}),
                            now,
                        );
                        if after.state != ApprovalState::Pending
                            && let Err(m) = self.evidence.approval(&after)
                        {
                            self.evidence_failed("approval", &m);
                        }
                        Ok(after)
                    }
                    Ok(Err(m)) => Err((409, m)),
                    Err(e) => Err((503, e.to_string())),
                };
            }
        }
        match self.store.decide(approval, approve, &approver.id, now) {
            Ok(Ok(a)) => {
                if let Err(m) = self.evidence.approval(&a) {
                    self.evidence_failed("approval", &m);
                }
                Ok(a)
            }
            Ok(Err(m)) => Err((409, m)),
            Err(e) => Err((503, e.to_string())),
        }
    }

    /// Escalate pending requests whose assigned role did not act within its time (M4). Run by the
    /// background pass and before the review queue is read. Returns how many moved.
    pub fn review_tick(&self) -> usize {
        let now = (self.clock)();
        let roles = self.store.roles().unwrap_or_default();
        let mut moved = 0;
        for a in self.store.approvals(Some("pending"), 500).unwrap_or_default() {
            if a.expires_at_ms <= now {
                continue;
            }
            let Some(tip) = &a.role else { continue };
            let Some(role) = roles.iter().find(|r| &r.id == tip) else { continue };
            let (Some(after), Some(next)) = (role.escalate_after_seconds, &role.escalates_to) else { continue };
            let since = a.escalated_ms.unwrap_or(a.requested_at_ms);
            if now < since.saturating_add(after * 1000) {
                continue;
            }
            let chain = self.store.approval_chain(a.id.as_str()).unwrap_or_default();
            if !chain.contains(next) {
                continue;
            }
            if self.store.escalate(a.id.as_str(), next, now).unwrap_or(false) {
                moved += 1;
                let _ = self.evidence.control(
                    "approval_escalated",
                    json!({"approval": a.id.as_str(), "from": tip.as_str(), "to": next.as_str(), "after_s": after}),
                    now,
                );
            }
        }
        moved
    }

    /// The review queue: every pending request with what a reviewer must see (who asked, the exact
    /// arguments, the rule and its version, how fresh the policy is, when it expires, who it waits
    /// for and whether it escalated) and, for `viewer`, whether they may decide it now.
    pub fn reviews(&self, viewer: Option<&Approver>) -> J {
        self.review_tick();
        let now = (self.clock)();
        let roles = self.store.roles().unwrap_or_default();
        let active = self.store.active().ok().flatten();
        let directory = self.store.approvers().unwrap_or_default();
        let mut items = vec![];
        for a in self.store.approvals(Some("pending"), 200).unwrap_or_default() {
            if a.expires_at_ms <= now {
                continue;
            }
            let chain = self.store.approval_chain(a.id.as_str()).unwrap_or_default();
            let tip_covers = a
                .role
                .as_ref()
                .and_then(|t| roles.iter().find(|r| &r.id == t))
                .map(|r| authority::covers(r, &subject(&a)).is_ok());
            let unit =
                a.role.as_ref().and_then(|t| roles.iter().find(|r| &r.id == t)).and_then(|r| r.amount_unit.clone());
            let mine = viewer.map(|v| may_still_decide(v, &roles, &a, &chain));
            let stuck = if a.role.is_none() {
                Some(
                    "No role covers this call, so nobody can approve it. An admin can add a role that does."
                        .to_string(),
                )
            } else if tip_covers == Some(false) {
                Some(format!(
                    "It escalated to {}, whose role does not cover this call: nobody new can approve it.",
                    a.role.as_ref().map(|r| r.as_str()).unwrap_or("?")
                ))
            } else {
                None
            };
            // B37: who has answered and who may still answer, the same for every reader, so the relay that asks people
            // does not need its own copy of the directory. Only on a request that needs several approvals or names who
            // asked for it: a single owner's request shows the same keys as before.
            let several = (a.approvals_needed.is_some() || a.requested_by.is_some()).then(|| {
                let mut still: Vec<&str> = directory
                    .iter()
                    .filter(|p| may_still_decide(p, &roles, &a, &chain).is_ok())
                    .map(|p| p.id.as_str())
                    .collect();
                still.sort_unstable();
                json!({
                    "approvals_needed": a.approvals_needed.unwrap_or(1),
                    "approvals_given": a.votes.iter().flatten().filter(|v| v.approve).count(),
                    "votes": a.votes.iter().flatten().map(|v| json!({"approver": v.approver.as_str(),
                        "decision": if v.approve { "approve" } else { "deny" }, "role": v.role.as_str(),
                        "at_ms": v.at_ms.to_string()})).collect::<Vec<_>>(),
                    "requested_by": a.requested_by.iter().flatten().map(|r| r.as_str()).collect::<Vec<_>>(),
                    "may_still_decide": still,
                })
            });
            let mut item = json!({
                "id": a.id.as_str(),
                "agent": a.principal.as_str(),
                "tool": a.tool.as_str(),
                "operation": a.operation,
                "arguments": a.arguments.as_ref().map(|m| serde_json::from_slice::<J>(&Value::Map(m.clone()).encode()).unwrap_or(J::Null)),
                "plain_arguments": a.arguments.as_ref().map(|m| m.iter().filter(|(k, _)| k.as_str() != "approval").filter_map(|(k, v)| util::scalar_text(v).map(|t| format!("{k}: {t}"))).collect::<Vec<_>>()),
                "amount": a.amount.as_ref().map(|v| authority::amount_words(v, unit.as_deref())),
                "rule": a.rule.as_ref().map(|r| r.as_str()),
                "rule_digest": a.rule_digest.as_ref().map(|d| d.as_str()),
                "policy_version": a.policy_version.map(|v| v.to_string()),
                "policy_age_ms": active.as_ref().map(|x| now.saturating_sub(x.activated_ms).to_string()),
                "requested_at_ms": a.requested_at_ms.to_string(),
                "expires_at_ms": a.expires_at_ms.to_string(),
                "waiting_for": a.role.as_ref().map(|r| r.as_str()),
                "escalated_ms": a.escalated_ms.map(|e| e.to_string()),
                "chain": chain.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                "stuck": stuck,
                "summary": a.summary,
                "you_may_decide": mine.as_ref().map(|m| m.is_ok()),
                "why_not": mine.and_then(|m| m.err()),
            });
            if let (Some(J::Object(extra)), Some(o)) = (several, item.as_object_mut()) {
                o.extend(extra);
            }
            items.push(item);
        }
        json!({"reviews": items, "warnings": self.directory_warnings()})
    }

    /// Grant a policy exception as `approver` (M4): only for a per-call rule of the active policy,
    /// bound to its exact digest, naming the calls it applies to, bounded in time and within the
    /// granting role's limit.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_exception(
        &self,
        approver: &Approver,
        rule: &str,
        matches: std::collections::BTreeMap<String, Value>,
        agent: Option<Id>,
        max_amount: Option<Value>,
        seconds: u64,
        reason: &str,
    ) -> Result<PolicyException, (u16, String)> {
        let now = (self.clock)();
        let Ok(Some(active)) = self.store.active() else { return Err((409, "no active policy".into())) };
        let Some(br) = active.bundle.rules.iter().find(|b| b.rule.id.as_str() == rule) else {
            return Err((404, format!("the active policy has no rule {rule}")));
        };
        let (tool, op) = match &br.rule.meaning.body {
            RuleBody::ArgumentAllowlist { tool, operation, .. }
            | RuleBody::CallBoundApproval { tool, operation, .. } => (tool.clone(), operation.clone()),
            _ => {
                return Err((
                    409,
                    format!(
                        "{rule} cannot have an exception: only argument allowlists and approval rules can; at-most-once rules, limits, kill switches and fail policies are never waived"
                    ),
                ));
            }
        };
        if reason.trim().is_empty() {
            return Err((400, "say why the exception is needed".into()));
        }
        let roles = self.store.roles().map_err(|e| (503, e.to_string()))?;
        let s = Subject {
            tenant: &self.cfg().tenant,
            tool: tool.as_str(),
            operation: &op,
            rule: Some(rule),
            amount: max_amount.as_ref(),
        };
        // The granting role must cover the rule (tenant, tool, operation, rule); its ceiling is
        // checked against the exception's own limit below, with that reason.
        let granting = approver
            .roles
            .iter()
            .filter_map(|r| roles.iter().find(|x| &x.id == r))
            .find(|r| {
                authority::covers(
                    &ApproverRole { max_amount: None, ..(*r).clone() },
                    &Subject { amount: None, ..s.clone() },
                )
                .is_ok()
            })
            .cloned();
        let Some(granting) = granting else {
            return Err((
                403,
                format!("{}'s roles do not cover the rule {rule} for this tool and tenant", approver.id),
            ));
        };
        let ex = PolicyException {
            id: id(format!("ex-{}", util::random_hex(6))),
            tenant: id(self.cfg().tenant.clone()),
            rule: br.rule.id.clone(),
            rule_digest: br.rule.digest.clone(),
            matches,
            agent,
            max_amount,
            from_ms: now,
            until_ms: now.saturating_add(seconds * 1000),
            approver: approver.id.clone(),
            reason: reason.to_string(),
            revoked_ms: None,
            revoked_by: None,
        };
        authority::check_exception(&ex, &granting, self.cfg().max_exception_seconds.unwrap_or(7 * 24 * 3600), now)
            .map_err(|e| (400, e))?;
        self.store.add_exception(&ex).map_err(|e| (503, e.to_string()))?;
        let _ = self.evidence.control(
            "exception_granted",
            json!({"exception": String::from_utf8_lossy(&ex.encode())}),
            now,
        );
        Ok(ex)
    }

    /// Fire the configured outbound `approval_webhook` asynchronously when a new call is held for approval
    /// (ADR-0052 slice 19). Delivery is non-blocking and failure NEVER blocks or alters the Guard decision.
    pub(crate) fn fire_approval_webhook(&self, a: &ApprovalRequest, now_ms: u64) {
        let Some(wh) = self.cfg().approval_webhook.clone() else { return };
        let approval = a.clone();
        let _ = std::thread::Builder::new().name("guard-approval-webhook".into()).spawn(move || {
            if let Err(e) = deliver_approval_webhook(&wh, &approval, now_ms) {
                eprintln!("geo-guard: approval_webhook delivery for {} failed: {e}", approval.id);
            }
        });
    }
}

// ------------------------------------------------ outbound signed approval webhook (ADR-0052 slice 19)

/// Compute the `X-Geometer-Signature` header value (`v0=<hex>`) over `v0:<timestamp_s>:<body>`.
pub fn sign_approval_webhook(secret: &str, timestamp_s: u64, body: &[u8]) -> String {
    let mut msg = format!("v0:{timestamp_s}:").into_bytes();
    msg.extend_from_slice(body);
    format!("v0={}", util::hmac_sha256_hex(secret.as_bytes(), &msg))
}

/// Constant-time verification of an `X-Geometer-Signature` header value.
pub fn verify_approval_webhook_signature(secret: &str, timestamp_s: u64, body: &[u8], header_sig: &str) -> bool {
    let want = sign_approval_webhook(secret, timestamp_s, body);
    util::ct_eq(&want, header_sig.trim())
}

/// Build the JSON body posted to `approval_webhook` when a call is held.
pub fn approval_webhook_payload(a: &ApprovalRequest) -> Vec<u8> {
    let amount = a.amount.as_ref().and_then(util::scalar_text);
    json!({
        "event": "approval.requested",
        "approval_id": a.id.as_str(),
        "tenant": a.tenant.as_str(),
        "agent": a.principal.as_str(),
        "tool": a.tool.as_str(),
        "operation": a.operation,
        "rule": a.rule.as_ref().map(|r| r.as_str()),
        "amount": amount,
        "role": a.role.as_ref().map(|r| r.as_str()),
        "summary": a.summary,
        "requested_at_ms": a.requested_at_ms.to_string(),
        "expires_at_ms": a.expires_at_ms.to_string(),
    })
    .to_string()
    .into_bytes()
}

/// Parse `http(s)://host[:port][/path[?query]]` into `(tls, host, port, path)`.
pub fn parse_webhook_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("unsupported webhook URL scheme: {url:?}"));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("webhook URL has empty host".into());
    }
    let default_port = if tls { 443 } else { 80 };
    let (host, port) = if let Some(rest_v6) = authority.strip_prefix('[') {
        let (h, tail) = rest_v6.split_once(']').ok_or("unclosed IPv6 host in webhook URL")?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| format!("invalid port {p:?}"))?,
            None if tail.is_empty() => default_port,
            None => return Err("invalid authority in webhook URL".into()),
        };
        (h.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| format!("invalid port {p:?}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    Ok((tls, host, port, path))
}

/// Deliver one signed POST to `cfg.url`.
pub fn deliver_approval_webhook_once(
    cfg: &crate::config::ApprovalWebhook,
    timestamp_s: u64,
    body: &[u8],
) -> Result<u16, String> {
    use std::io::BufReader;
    use std::net::{TcpStream, ToSocketAddrs as _};
    use std::time::Duration;

    let (tls, host, port, path) = parse_webhook_url(&cfg.url)?;
    let timeout = Duration::from_millis(cfg.timeout_ms.unwrap_or(3_000).max(100));
    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {host}:{port}"))?;
    let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let host_header = if (tls && port == 443) || (!tls && port == 80) { host.clone() } else { format!("{host}:{port}") };
    let sig = sign_approval_webhook(&cfg.secret, timestamp_s, body);
    let req = geo_gateway::http::Request {
        method: "POST".into(),
        path,
        headers: vec![
            ("Host".into(), host_header),
            ("Content-Type".into(), "application/json".into()),
            ("X-Geometer-Timestamp".into(), timestamp_s.to_string()),
            ("X-Geometer-Signature".into(), sig),
        ],
        body: body.to_vec(),
    };
    let resp = if tls {
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
        let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls versions: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server_name =
            rustls::pki_types::ServerName::try_from(host.clone()).map_err(|_| format!("invalid TLS host {host:?}"))?;
        let conn = rustls::ClientConnection::new(std::sync::Arc::new(tls_cfg), server_name)
            .map_err(|e| format!("tls client: {e}"))?;
        let mut tls_stream = rustls::StreamOwned::new(conn, stream);
        geo_gateway::http::write_request(&mut tls_stream, &req).map_err(|e| format!("write: {e}"))?;
        geo_gateway::http::read_response(&mut BufReader::new(tls_stream)).map_err(|e| format!("read: {e}"))?
    } else {
        let mut s = stream;
        geo_gateway::http::write_request(&mut s, &req).map_err(|e| format!("write: {e}"))?;
        geo_gateway::http::read_response(&mut BufReader::new(s)).map_err(|e| format!("read: {e}"))?
    };
    Ok(resp.status)
}

/// Deliver a signed approval webhook with retries on transient failures (network errors, HTTP 429, or 5xx).
pub fn deliver_approval_webhook(
    cfg: &crate::config::ApprovalWebhook,
    a: &ApprovalRequest,
    now_ms: u64,
) -> Result<u16, String> {
    let body = approval_webhook_payload(a);
    let ts = now_ms / 1000;
    let max_retries = cfg.max_retries.unwrap_or(3).min(5);
    let base_backoff = cfg.backoff_ms.unwrap_or(200);
    let mut last_err = String::new();
    for attempt in 0..=max_retries {
        match deliver_approval_webhook_once(cfg, ts, &body) {
            Ok(status) if (200..300).contains(&status) => return Ok(status),
            Ok(status) if status == 429 || status >= 500 => {
                last_err = format!("HTTP {status}");
            }
            Ok(status) => {
                // Non-retryable 4xx (e.g. 400/401/403/404): do not retry.
                return Err(format!("HTTP {status} (not retried)"));
            }
            Err(e) => {
                last_err = e;
            }
        }
        if attempt < max_retries && base_backoff > 0 {
            let delay = base_backoff.saturating_mul(1u64 << attempt.min(4));
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
    }
    Err(format!("exhausted {} attempt(s): {last_err}", max_retries + 1))
}

#[cfg(test)]
mod webhook_tests {
    use super::*;

    #[test]
    fn signature_is_deterministic_and_verifies_in_constant_time() {
        let body = br#"{"event":"approval.requested","approval_id":"ap-1"}"#;
        let sig = sign_approval_webhook("whsec_test_123", 1_800_000_000, body);
        assert!(sig.starts_with("v0=") && sig.len() == 67, "{sig}");
        assert!(verify_approval_webhook_signature("whsec_test_123", 1_800_000_000, body, &sig));
        assert!(!verify_approval_webhook_signature("wrong_secret", 1_800_000_000, body, &sig));
        assert!(!verify_approval_webhook_signature("whsec_test_123", 1_800_000_001, body, &sig));
        assert!(!verify_approval_webhook_signature("whsec_test_123", 1_800_000_000, b"{}", &sig));
    }

    #[test]
    fn webhook_url_parsing_handles_http_https_ports_and_paths() {
        assert_eq!(
            parse_webhook_url("https://hooks.example.com/guard/approvals?env=prod").unwrap(),
            (true, "hooks.example.com".into(), 443, "/guard/approvals?env=prod".into())
        );
        assert_eq!(
            parse_webhook_url("http://127.0.0.1:9001/hook").unwrap(),
            (false, "127.0.0.1".into(), 9001, "/hook".into())
        );
        assert_eq!(
            parse_webhook_url("http://localhost").unwrap(),
            (false, "localhost".into(), 80, "/".into())
        );
        assert!(parse_webhook_url("ftp://example.com/hook").is_err());
    }
}
