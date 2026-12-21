//! Live R11: TLS tool endpoints (ADR-0022). Real HTTP stacks call
//! `https://api.github.com` inside sandboxed containers and are answered by a
//! TLS-terminating gateway and a recording double; pinned, HTTP/2-only and
//! unknown-host clients are reported or refused; the CA key never leaves the
//! host and no host trust store changes. Run with `-- --ignored` (Docker).

#[allow(unused_imports)]
use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions};
use std::path::PathBuf;
use std::process::Command;

fn log(l: &str) {
    eprintln!("    {l}");
}

struct Guard(Env);
impl Drop for Guard {
    fn drop(&mut self) {
        for p in self.0.teardown(true) {
            eprintln!("cleanup problem: {p}");
        }
        let l = std::env::temp_dir().join("geo-test-r11-tls-pulled-images");
        geo_env::images::remove_pulled(&geo_env::images::ledger_entries(&l), Some(&l));
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/r11/tls-clients")
        .canonicalize()
        .unwrap()
}

fn sh(cmd: &str) -> String {
    let o = Command::new("sh").arg("-c").arg(cmd).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// What the host's trust could be changed through, hashed: the login/System keychains' certificate
/// lists, user trust settings, and the system PEM bundle.
fn host_trust_fingerprint() -> String {
    let mut s = String::new();
    for c in [
        "security find-certificate -a -Z 2>&1 | shasum",
        "security dump-trust-settings 2>&1 | shasum",
        "security dump-trust-settings -d 2>&1 | shasum",
        "shasum /etc/ssl/cert.pem 2>&1",
    ] {
        s.push_str(&sh(c));
    }
    s
}

fn lines(out: &str) -> Vec<serde_json::Value> {
    out.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn ok(rs: &[serde_json::Value], name: &str) -> bool {
    rs.iter().find(|r| r["client"] == name).unwrap_or_else(|| panic!("no result for {name}: {rs:?}"))["ok"] == true
}

#[test]
#[ignore = "needs Docker"]
fn https_clients_are_served_pinned_and_h2_clients_are_reported_and_the_ca_key_stays_home() {
    let host_before = host_trust_fingerprint();
    let r = root();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut o = EnvOptions::new("test-r11", "tls");
    o.secrets = planned.secrets;
    o.verify_determinism = false;
    o.tls_dir = Some(home.path().join("tls"));
    o.pull_ledger = Some(std::env::temp_dir().join("geo-test-r11-tls-pulled-images"));
    let mut e = Env::provision(&r, &files, planned.spec, o, &log).unwrap();
    e.attach_observers().unwrap();
    let env = Guard(e);
    let e = &env.0;
    assert!(e.spec.tools.iter().any(|t| t.port == 443), "the tool is a TLS endpoint");

    let node = lines(&e.exec("node-client", "node /app/clients.mjs").unwrap());
    let py = lines(&e.exec("py-client", "python /app/clients.py").unwrap());
    for r in node.iter().chain(&py) {
        log(&r.to_string());
    }
    // Served: real HTTP stacks, no configuration in the client.
    for c in ["node:fetch", "node:https_module", "node:octokit"] {
        assert!(ok(&node, c), "{c}: {node:?}");
    }
    for c in ["py:urllib", "py:http_client_strict", "py:requests", "py:httpx"] {
        assert!(ok(&py, c), "{c}: {py:?}");
    }
    // Reported or refused, never served.
    for c in ["node:pinned_fingerprint", "node:http2_only", "node:unknown_host"] {
        assert!(!ok(&node, c), "{c} must not be served");
    }
    for c in ["py:certifi_pinned", "py:unknown_host"] {
        assert!(!ok(&py, c), "{c} must not be served");
    }
    // The double's own record: exactly the seven served calls reached it.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let reqs = e.tool_requests("github").unwrap();
    let reached = reqs.iter().filter(|r| r["path"].as_str().is_some_and(|p| p.starts_with("/repos/acme/shop"))).count();
    log(&format!("double request log: {reqs:?}"));
    let dispatched = e
        .take_observations()
        .iter()
        .filter(|o| o.phase == geo_contracts::Phase::Dispatched && o.op.name == "github.get_repo")
        .count();
    log(&format!("gateway dispatched {dispatched}, double logged {reached}"));
    assert_eq!(dispatched, 7, "every served call is observed by the gateway");
    assert_eq!(reached, 7, "and reaches the double");
    // The gateway says what it could not serve.
    let rep = e.tls_report().unwrap();
    assert_eq!(rep.len(), 1);
    let kinds: Vec<&str> = rep[0].events.iter().map(|x| x.kind.as_str()).collect();
    assert!(kinds.contains(&"h2_only"), "{kinds:?}");
    assert!(kinds.contains(&"client_rejected_certificate") || kinds.contains(&"closed_after_handshake"), "{kinds:?}");
    // Connections are reused within a process (Node's fetch and Octokit share a pool): fewer handshakes than calls.
    assert!((4..=7 + 2).contains(&rep[0].handshakes_completed), "{}", rep[0].handshakes_completed);
    // The unknown https host got no answer from anywhere (NXDOMAIN): nothing on the double for it.
    assert!(reqs.iter().all(|r| !r.to_string().contains("evil.example")));

    // The CA key never left the host.
    let inst = e.state.instance.clone();
    let ca_dir = home.path().join("tls").join(&inst);
    let key = std::fs::read_to_string(ca_dir.join("ca.key")).unwrap();
    let body: String = key.lines().filter(|l| !l.starts_with("-----")).collect::<Vec<_>>().join("");
    let needle = &body[body.len() / 4..body.len() / 4 + 40];
    let mut all: Vec<String> = e.state.containers.values().cloned().collect();
    all.extend(e.state.gateways.values().map(|g| g.0.clone()));
    for c in &all {
        let exported = sh(&format!("docker export {c} | grep -c -a -F '{needle}'"));
        assert_eq!(exported.trim(), "0", "CA key material found in container {c}");
        let inspected = sh(&format!("docker inspect {c}"));
        assert!(!inspected.contains(needle) && !inspected.contains("ca.key"), "CA key in inspect of {c}");
    }
    assert_eq!(std::fs::metadata(ca_dir.join("ca.key")).unwrap().permissions().mode_bits(), 0o600);
    // The CA certificate *is* in the application containers, and only there.
    let ca_crt = std::fs::read_to_string(ca_dir.join("ca.crt")).unwrap();
    let ca_needle: String = ca_crt.lines().filter(|l| !l.starts_with("-----")).nth(2).unwrap().to_string();
    for c in e
        .state
        .containers
        .iter()
        .filter(|(k, _)| k.as_str() == "node-client" || k.as_str() == "py-client")
        .map(|(_, c)| c)
    {
        assert_eq!(
            sh(&format!("docker exec {c} sh -c \"grep -c -F '{ca_needle}' /etc/ssl/certs/ca-certificates.crt\""))
                .trim(),
            "1",
            "{c}"
        );
    }

    // Teardown removes the CA (key included); the host's trust is byte-for-byte what it was.
    drop(env);
    assert!(!ca_dir.exists(), "the CA key must be removed at teardown");
    assert_eq!(host_trust_fingerprint(), host_before, "the host trust store changed");
    assert!(
        !sh("security find-certificate -a -c 'Geometer test CA' 2>&1").contains("Geometer test CA"),
        "no keychain holds the test CA"
    );
}

trait Bits {
    fn mode_bits(&self) -> u32;
}
impl Bits for std::fs::Permissions {
    fn mode_bits(&self) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        self.mode() & 0o777
    }
}
