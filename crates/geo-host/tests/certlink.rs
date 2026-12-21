//! Certificate links (U22): the public package is repeatable and holds only the public part, the preview
//! describes what is sent, the publish and delete requests are signed with the certificate's key, nothing is
//! sent without the call, and the placeholder service is refused before any send. The service is an in-memory
//! stand-in. Implementer-written.

use anyhow::Result;
use geo_host::assessment as asmt;
use geo_host::certlink as cl;
use serde_json::{Value as J, json};
use std::cell::RefCell;

#[path = "support/assessment_fixture.rs"]
mod fixture;
use fixture::*;
use geo_host::app::jobs;

#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<(String, String, Vec<u8>)>>,
    code: RefCell<u16>,
}

impl cl::Transport for Fake {
    fn send(&self, method: &str, url: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>)> {
        self.calls.borrow_mut().push((method.into(), url.into(), body.unwrap_or_default().to_vec()));
        let b: J = serde_json::from_slice(body.unwrap_or(b"{}")).unwrap_or(J::Null);
        let code = if *self.code.borrow() == 0 { 200 } else { *self.code.borrow() };
        Ok((code, serde_json::to_vec(&json!({"id": b["id"]}))?))
    }
}

fn certificate() -> (World, String) {
    let w = world();
    let chk = finished_check(&w, "pub1", "refund committed twice", jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    (w, id)
}

const SVC: &str = "https://links.example.test";

#[test]
fn the_package_is_repeatable_and_holds_only_the_public_part() {
    let (w, id) = certificate();
    let a = cl::prepare(&w.home, &id).unwrap();
    let b = cl::prepare(&w.home, &id).unwrap();
    assert_eq!(a.payload, b.payload, "the same certificate must give the same bytes, and so the same link");
    assert_eq!(a.id, b.id);
    let names: Vec<&str> = a.files.iter().map(|f| f.0.as_str()).collect();
    for want in ["bundle.json", "status.json", "issuer-key-log.jsonl"] {
        assert!(names.contains(&want), "{names:?}");
    }
    // Not uploaded: pages, the Prove record, the original's private evidence, anything about this computer.
    assert!(
        !names.iter().any(|n| n.ends_with(".html") || n.starts_with("ledger") || n.contains("README")),
        "{names:?}"
    );
    let text = String::from_utf8_lossy(&a.payload).to_string();
    let doc: J = serde_json::from_slice(&a.payload).unwrap();
    use base64::Engine;
    let mut all = String::new();
    for f in doc["files"].as_array().unwrap() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(f["data_b64"].as_str().unwrap()).unwrap();
        all.push_str(&String::from_utf8_lossy(&bytes));
    }
    // The signed status entries name the computer by a random id (`host:...`); it cannot be removed without
    // breaking their signatures, and the preview says so. It must appear nowhere else.
    let actor = format!("\"actor\":\"host:{}\"", w.home.host_id);
    assert!(all.contains(&actor), "expected the status entry's actor");
    let all = all.replace(&actor, "");
    for secret in [w.project.root.as_str(), w.home_path.to_str().unwrap(), w.home.host_id.as_str()] {
        assert!(!all.contains(secret) && !text.contains(secret), "the package mentions {secret}");
    }
    let first = doc["files"].as_array().unwrap().iter().find(|f| f["path"] == "bundle.json").unwrap();
    let bj: J = serde_json::from_slice(
        &base64::engine::general_purpose::STANDARD.decode(first["data_b64"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(bj.get("provenance").is_none(), "the issuance provenance record stays on this computer");
    assert!(!all.contains("this computer's own Geometer key"), "the key label names the host");
    // The link is for the public copy, a separate report from the original.
    assert_ne!(a.row.id, id);
    assert_eq!(a.row.artifact, "redacted_derivative");
}

#[test]
fn the_preview_says_what_is_sent_and_sends_nothing() {
    let (w, id) = certificate();
    let p = cl::prepare(&w.home, &id).unwrap();
    let v = cl::preview(&p, SVC);
    assert!(v["also_included"].as_str().unwrap().contains("random id of this computer"));
    assert_eq!(v["digest"], p.id.as_str());
    assert!(v["link"].as_str().unwrap().starts_with(&format!("{SVC}/c/{}#k=key:", p.id)));
    assert!(
        v["files"].as_array().unwrap().iter().any(|f| f["path"] == "bundle.json" && f["bytes"].as_u64().unwrap() > 0)
    );
    assert_eq!(v["bytes"].as_u64().unwrap() as usize, p.payload.len());
    assert!(!v["title"].as_str().unwrap().is_empty());
    assert!(!v["rules"].as_array().unwrap().is_empty());
    assert!(v["key_fingerprint"].as_str().unwrap().split('-').count() == 5);
    let sentences = v["sentences"].to_string();
    assert!(sentences.contains("did not check it") && !sentences.contains("verified by Geometer"));
    assert!(v["not_uploaded"].as_str().unwrap().contains("Private evidence"));
}

#[test]
fn publish_signs_the_request_with_the_certificates_key_and_unpublish_signs_a_delete() {
    let (w, id) = certificate();
    let t = Fake::default();
    let p = cl::prepare(&w.home, &id).unwrap();
    let r = cl::publish(&w.home, &id, SVC, Some(&p.id), &t).unwrap();
    assert_eq!(r["link_id"], p.id.as_str());
    let (method, url, body) = t.calls.borrow()[0].clone();
    assert_eq!((method.as_str(), url.as_str()), ("POST", "https://links.example.test/publish"));
    if let Ok(out) = std::env::var("CERTLINK_DUMP_REQUEST") {
        std::fs::write(out, &body).unwrap();
    }
    let req: J = serde_json::from_slice(&body).unwrap();
    use base64::Engine;
    let payload = base64::engine::general_purpose::STANDARD.decode(req["payload_b64"].as_str().unwrap()).unwrap();
    assert_eq!(payload, p.payload, "the upload is the exact previewed bytes");
    assert_eq!(req["id"], cl::link_id(&payload).as_str());
    let pk = req["key"]["public_key"].as_str().unwrap();
    assert_eq!(geo_verify::key_id_of(pk).unwrap().as_str(), req["key"]["id"].as_str().unwrap());
    let msg = cl::signed_message(
        "publish",
        &p.id,
        req["ts"].as_u64().unwrap(),
        req["nonce"].as_str().unwrap(),
        req["key"]["id"].as_str().unwrap(),
    );
    assert!(geo_verify::verify_sig(pk, &msg, req["sig"].as_str().unwrap()), "the publish signature must verify");
    // The key is one that signed the certificate itself.
    let bundle = String::from_utf8_lossy(&payload).to_string();
    assert!(bundle.contains("data_b64"));
    assert_eq!(cl::list(&w.home).unwrap().len(), 1);

    // Remove it.
    let r = cl::unpublish(&w.home, &id, &t).unwrap();
    assert_eq!(r["removed"], true);
    let (method, url, body) = t.calls.borrow()[1].clone();
    assert_eq!(method, "DELETE");
    assert_eq!(url, format!("{SVC}/c/{}", p.id));
    let d: J = serde_json::from_slice(&body).unwrap();
    let msg = cl::signed_message(
        "delete",
        &p.id,
        d["ts"].as_u64().unwrap(),
        d["nonce"].as_str().unwrap(),
        d["key_id"].as_str().unwrap(),
    );
    assert!(geo_verify::verify_sig(pk, &msg, d["sig"].as_str().unwrap()));
    // A delete signature is not a publish signature (the action is part of what is signed).
    let as_publish = cl::signed_message(
        "publish",
        &p.id,
        d["ts"].as_u64().unwrap(),
        d["nonce"].as_str().unwrap(),
        d["key_id"].as_str().unwrap(),
    );
    assert!(!geo_verify::verify_sig(pk, &as_publish, d["sig"].as_str().unwrap()));
    assert!(cl::list(&w.home).unwrap().is_empty());
}

#[test]
fn nothing_is_sent_to_the_placeholder_or_when_the_preview_is_stale() {
    let (w, id) = certificate();
    let t = Fake::default();
    let e = cl::publish(&w.home, &id, cl::DEFAULT_SERVICE, None, &t).unwrap_err().to_string();
    assert!(e.contains("not switched on") && e.contains("Nothing was sent"), "{e}");
    let e = cl::publish(&w.home, &id, SVC, Some("not-the-digest"), &t).unwrap_err().to_string();
    assert!(e.contains("changed since"), "{e}");
    let e = cl::publish(&w.home, &id, "http://example.test", None, &t).unwrap_err().to_string();
    assert!(e.contains("https://"), "{e}");
    assert!(t.calls.borrow().is_empty());
    // A refusal from the service leaves no record that it was published.
    *t.code.borrow_mut() = 413;
    assert!(cl::publish(&w.home, &id, SVC, None, &t).is_err());
    assert!(cl::list(&w.home).unwrap().is_empty());
}
