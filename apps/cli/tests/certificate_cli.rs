//! `geo certificate publish / unpublish` (U22) against a stand-in link service on this computer: the preview
//! lists what would be uploaded and sends nothing, publishing needs a yes (or --yes in a script), the request
//! is signed with the certificate's key, the placeholder service is refused before any connection, and
//! unpublish sends a signed delete. Implementer-written.

#[path = "../../../crates/geo-host/tests/support/assessment_fixture.rs"]
mod fixture;

use fixture::*;
use geo_host::app::jobs;
use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

/// A service that answers every request with `{"id": <the id it was sent>}` and records what it received.
fn stand_in() -> (String, Seen) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { break };
            let mut buf = vec![];
            let mut tmp = [0u8; 8192];
            let (head_end, len) = loop {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (p + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf[..head_end.saturating_sub(4)]).to_string();
            let mut it = head.split_whitespace();
            let (method, path) = (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string());
            let body = buf[head_end..].to_vec();
            let id = serde_json::from_slice::<J>(&body).ok().map(|v| v["id"].clone()).unwrap_or(J::Null);
            s2.lock().unwrap().push((method, path, body));
            let reply = json!({ "id": id }).to_string();
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (url, seen)
}

fn geo(home: &Path, args: &[&str]) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_geo"))
        .arg("--home")
        .arg(home)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into(),
        String::from_utf8_lossy(&o.stderr).into(),
    )
}

fn certificate() -> (World, String) {
    let w = world();
    let chk = finished_check(&w, "cl1", "refund committed twice", jobs::CheckState::Completed);
    let id = geo_host::assessment::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    (w, id)
}

#[test]
fn preview_lists_what_is_uploaded_and_sends_nothing() {
    let (w, id) = certificate();
    let (svc, seen) = stand_in();
    let (code, out, err) = geo(&w.home_path, &["certificate", "publish", &id, "--to", &svc, "--preview"]);
    assert_eq!(code, 0, "{err}");
    for want in [
        "Files that will be uploaded:",
        "bundle.json",
        "status.json",
        "Issuer key:",
        "Anyone with the link can read this certificate.",
        "Geometer stores it and did not check it.",
        "published by you, the builder",
        "Not uploaded: Private evidence",
        "Nothing was sent (--preview).",
    ] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
    assert!(!out.to_lowercase().contains("verified by geometer") && !out.to_lowercase().contains("certified by"));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn publish_needs_a_yes_and_the_placeholder_is_refused() {
    let (w, id) = certificate();
    let (svc, seen) = stand_in();
    // Not a terminal and no --yes: it refuses instead of assuming a yes.
    let (code, out, err) = geo(&w.home_path, &["certificate", "publish", &id, "--to", &svc]);
    assert_ne!(code, 0);
    assert!(err.contains("not an interactive terminal"), "{err}");
    assert!(out.contains("Files that will be uploaded:"), "the preview is still shown");
    // The default service is a placeholder: nothing is sent even with --yes.
    let (code, _, err) = geo(&w.home_path, &["certificate", "publish", &id, "--yes"]);
    assert_ne!(code, 0);
    assert!(err.contains("not switched on yet") && err.contains("Nothing was sent"), "{err}");
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn publish_then_unpublish_send_signed_requests() {
    let (w, id) = certificate();
    let (svc, seen) = stand_in();
    let (code, out, err) = geo(&w.home_path, &["certificate", "publish", &id, "--to", &svc, "--yes"]);
    assert_eq!(code, 0, "{err}\n{out}");
    assert!(out.contains("Published by you. Geometer stores it and did not check it."), "{out}");
    let link = out.lines().find_map(|l| l.strip_prefix("Link: ")).unwrap().to_string();
    assert!(link.starts_with(&format!("{svc}/c/")) && link.contains("#k=key:"), "{link}");
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].0.as_str(), s[0].1.as_str()), ("POST", "/publish"));
        let req: J = serde_json::from_slice(&s[0].2).unwrap();
        let pk = req["key"]["public_key"].as_str().unwrap();
        let msg = geo_host::certlink::signed_message(
            "publish",
            req["id"].as_str().unwrap(),
            req["ts"].as_u64().unwrap(),
            req["nonce"].as_str().unwrap(),
            req["key"]["id"].as_str().unwrap(),
        );
        assert!(geo_verify::verify_sig(pk, &msg, req["sig"].as_str().unwrap()));
    }
    let (_, out, _) = geo(&w.home_path, &["certificate", "published"]);
    assert!(out.contains(&link.split('#').next().unwrap().to_string()), "{out}");

    let (code, out, err) = geo(&w.home_path, &["certificate", "unpublish", &id]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Removed."), "{out}");
    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[1].0, "DELETE");
    assert!(s[1].1.starts_with("/c/"));
    let (_, out, _) = geo(&w.home_path, &["certificate", "published"]);
    assert!(out.contains("Nothing is published"), "{out}");
}
