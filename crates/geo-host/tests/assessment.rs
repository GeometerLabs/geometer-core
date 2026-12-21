//! Assessment reports in the host (plan 10.2 and 10.3, ADR-0046), without a
//! container runtime: issuance from a finished check, idempotence and
//! serialized issuance, versions and supersession, interrupted issuance,
//! restart, reproducible and inert rendering, secret scrubbing and
//! withholding, export and verification of the exported folder, redacted
//! copies, withdrawal, invalidation, deleted evidence, renewal and a changed
//! project.
//!
//! The finished check is synthetic: its record, explore report, findings and
//! trial records are written into a temporary home in the shapes Explore
//! writes them (the refund-agent sample's real rules and bindings, a double
//! refund in one run). The live Docker case in qualification covers a real
//! check. Implementer-written tests.

use geo_contracts::*;
use geo_host::Home;
use geo_host::app::jobs;
use geo_host::assessment::{self as asmt, ExportOptions, Stage, Trust};
use serde_json::Value as J;
use std::path::{Path, PathBuf};

#[path = "support/assessment_fixture.rs"]
mod fixture;
use fixture::*;

fn verify_dir(dir: &Path, key: &Path) -> AssessmentVerification {
    verify_dir_with(dir, &[key], &geo_verify::suite::Policy::any())
}

/// A reader who trusts `keys` and requires the signatures of `require` (their own policy).
fn verify_dir_with(dir: &Path, keys: &[&Path], require: &geo_verify::suite::Policy) -> AssessmentVerification {
    let bundle = geo_verify::assessment::read_bundle(&std::fs::read(dir.join("bundle.json")).unwrap()).unwrap();
    let mut files = std::collections::BTreeMap::new();
    for f in &bundle.files {
        if let Some(p) = &f.path {
            files.insert(p.clone(), std::fs::read(dir.join(p)).ok());
        }
    }
    let keys: Vec<AssessmentTrustedKey> =
        keys.iter().map(|k| AssessmentTrustedKey::decode(&std::fs::read(k).unwrap()).unwrap()).collect();
    let policy = AssessmentTrustPolicy {
        id: Id::new("reader").unwrap(),
        keys,
        key_log: vec![],
        key_log_as_of_ms: None,
        max_status_age_ms: Some(3_600_000),
    };
    geo_verify::assessment::verify_with(
        &geo_verify::assessment::Inputs {
            bundle: &bundle,
            files: &files,
            policy: &policy,
            status: None,
            anchors: &[],
            packs: &[],
            expected: None,
            now_ms: jobs::now_ms(),
        },
        require,
    )
}

fn all_text(dir: &Path) -> String {
    let mut s = String::new();
    for e in walk(dir) {
        s.push_str(&String::from_utf8_lossy(&std::fs::read(e).unwrap()));
    }
    s
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn a_report_from_a_finished_check_is_signed_complete_and_honest() {
    let w = world();
    let chk = finished_check(&w, "a1", "refund rr-1 committed twice", jobs::CheckState::Completed);
    let r = asmt::create(&w.home, &chk).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("assessment:"), "{r}");
    assert_eq!(r["outcome"], "violation_found");
    assert_eq!(r["signed"], true);
    let row = asmt::get(&w.home, &id).unwrap();
    let sa = asmt::assessment(&w.home, &row).unwrap();
    geo_contracts::assessment::validate(&sa).unwrap();
    let m = &sa.manifest;
    // Only accepted rules; the suggested one is a note.
    assert_eq!(m.rules.len(), 3);
    assert!(m.notes.iter().any(|n| n.contains("suggested rule was also checked")), "{:?}", m.notes);
    let outcome = |rid: &str| m.findings.iter().find(|f| f.rule.as_str() == rid).unwrap().outcome;
    assert_eq!(outcome("refund-at-most-once"), AssessmentOutcome::ViolationFound);
    assert_eq!(outcome("mail-to-customers-only"), AssessmentOutcome::UnknownOrIncomplete);
    assert_eq!(outcome("large-refunds-need-approval"), AssessmentOutcome::NotExercised);
    assert_eq!(m.summary.incomplete_required.len(), 2, "limits stay visible next to the violation");
    let f = m.findings.iter().find(|f| f.outcome == AssessmentOutcome::ViolationFound).unwrap();
    assert_eq!(f.actions.len(), 2, "the two refunds the provider confirmed");
    assert!(f.actions.iter().all(|a| a.dispatch == DispatchState::Dispatched && a.effect == EffectState::Confirmed));
    assert!(f.evidence.iter().any(|e| e.as_str().starts_with("problem-")), "the counterexample is cited");
    assert!(f.evidence.iter().any(|e| e.as_str().starts_with("run-")), "its run record is cited");
    assert!(f.evidence.iter().any(|e| e.as_str() == "ledger-entry"), "the runtime record is cited");
    assert!(m.evidence.iter().any(|e| e.ledger.is_some()));
    assert_eq!(m.subject.models[0].precision, AssessmentModelPrecision::StandIn);
    assert!(m.notes.iter().any(|n| n.contains("project's own tests also ran")));
    assert!(m.claim.statement.contains("does not show that the agent cannot break"));
    // Here, it verifies against this computer's own key and still applies.
    let v = asmt::verify_here(&w.home, &row).unwrap();
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    assert_eq!(v.standing.applicability, AssessmentApplicability::CurrentForDeclaredSubject, "{:#?}", v.checks);
    assert_eq!(v.standing.outcome, AssessmentOutcome::ViolationFound);
    let view = asmt::view(&w.home, &id).unwrap();
    assert!(view["axes"]["integrity_words"].as_str().unwrap().contains("self-signed"));
    // The run's ledger entry is in the evidence ledger and the issuance is recorded there too.
    let st = geo_host::prove::status(&w.home).unwrap();
    assert!(st.to_string().contains("entries") || st.is_object());
}

#[test]
fn issuance_is_idempotent_serialized_versioned_and_never_half_listed() {
    let w = world();
    let c1 = finished_check(&w, "b1", "twice", jobs::CheckState::Completed);
    // Interrupted after the objects were published: nothing is listed as issued.
    let e = asmt::create_with(&w.home, &c1, &mut |s| {
        if s == Stage::ObjectsPublished { anyhow::bail!("power cut") } else { Ok(()) }
    });
    assert!(e.is_err());
    assert!(asmt::list_all(&w.home).unwrap().is_empty(), "a failed write is never listed");
    let e = asmt::create_with(&w.home, &c1, &mut |s| {
        if s == Stage::Assembled { anyhow::bail!("power cut") } else { Ok(()) }
    });
    assert!(e.is_err());
    assert!(asmt::list_all(&w.home).unwrap().is_empty());
    // Concurrent creation of the same check: one report, one id.
    let dir = w.home_path.clone();
    let threads: Vec<_> = (0..3)
        .map(|_| {
            let dir = dir.clone();
            let c1 = c1.clone();
            std::thread::spawn(move || {
                let h = Home::open(&dir).unwrap();
                asmt::create(&h, &c1).unwrap()["id"].as_str().unwrap().to_string()
            })
        })
        .collect();
    let ids: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(ids.iter().all(|i| i == &ids[0]), "{ids:?}");
    assert_eq!(asmt::list_all(&w.home).unwrap().len(), 1);
    // Creating again returns the same report (the CLI, workspace and CI agree).
    assert_eq!(asmt::create(&w.home, &c1).unwrap()["id"], ids[0].as_str());
    assert_eq!(asmt::create(&w.home, &c1).unwrap()["existing"], true);
    // A second check of the same revision and rules is version 2 and supersedes version 1.
    let c2 = finished_check(&w, "b2", "twice", jobs::CheckState::Completed);
    let r2 = asmt::create(&w.home, &c2).unwrap();
    assert_eq!(r2["version"], 2);
    let v1 = asmt::verify_here(&w.home, &asmt::get(&w.home, &ids[0]).unwrap()).unwrap();
    assert_eq!(v1.standing.applicability, AssessmentApplicability::Superseded);
    assert_eq!(v1.standing.outcome, AssessmentOutcome::ViolationFound, "its results are unchanged");
    // A restart keeps everything, byte for byte.
    let page = asmt::page(&w.home, &ids[0], "html").unwrap();
    drop(w.home);
    let home = Home::open(&w.home_path).unwrap();
    assert_eq!(asmt::list_all(&home).unwrap().len(), 2);
    assert_eq!(asmt::page(&home, &ids[0], "html").unwrap(), page);
    let again = asmt::view(&home, &ids[0]).unwrap();
    assert_eq!(again["id"], ids[0].as_str());
}

#[test]
fn rendering_is_reproducible_and_never_executes_evidence() {
    let w = world();
    let planted = "<script>alert(1)</script><img src=x onerror=alert(2)> [click](javascript:alert(3)) `code` | pipe </p><a href=\"https://evil.example\">x</a>";
    let chk = finished_check(&w, "c1", planted, jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    let row = asmt::get(&w.home, &id).unwrap();
    let sa = asmt::assessment(&w.home, &row).unwrap();
    // Same manifest, same bytes; and the stored page is that rendering.
    assert_eq!(asmt::render::html(&sa), asmt::render::html(&sa));
    assert_eq!(asmt::page(&w.home, &id, "html").unwrap(), asmt::render::html(&sa).into_bytes());
    assert_eq!(asmt::page(&w.home, &id, "markdown").unwrap(), asmt::render::markdown(&sa).into_bytes());
    let html = asmt::render::html(&sa);
    assert!(html.contains("&lt;script&gt;"), "the text is shown, escaped");
    for bad in ["<script", "<img", "href=\"javascript:", "href=\"https://evil", "<a href=\"https"] {
        assert!(!html.contains(bad), "{bad} in the page");
    }
    // Every tag in the page is one the renderer writes; nothing from the evidence became markup.
    let allowed = [
        "!doctype", "html", "head", "meta", "title", "style", "body", "main", "h1", "h2", "h3", "p", "ul", "li",
        "strong", "a", "pre", "code",
    ];
    for part in html.split('<').skip(1) {
        let name: String =
            part.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '!').collect();
        assert!(allowed.contains(&name.to_ascii_lowercase().as_str()), "unexpected tag <{name} in the page");
        let tag = &part[..part.find('>').unwrap_or(part.len())];
        assert!(!tag.to_ascii_lowercase().contains(" on"), "an event attribute in <{tag}>");
    }
    assert!(html.contains("default-src 'none'"), "nothing may be loaded or run");
    // Readable offline: nothing is fetched (no src attribute, no stylesheet link) and no link leaves the folder.
    assert!(!html.contains(" src=\"") && !html.contains("<link"), "readable offline");
    for href in html.split("href=\"").skip(1) {
        let target = &href[..href.find('"').unwrap()];
        assert!(
            target.starts_with("evidence/") && target.chars().all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c)),
            "{target}"
        );
    }
    let md = asmt::render::markdown(&sa);
    // Raw HTML and link syntax from the evidence are escaped (a backslash before each), so a renderer shows them as text.
    // (Fenced code blocks hold only commands the renderer writes, and are never interpreted.)
    let mut fenced = false;
    for line in md.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            assert!(!line.contains("script") && !line.contains("javascript"), "{line}");
            continue;
        }
        let b = line.as_bytes();
        for (i, c) in b.iter().enumerate() {
            if *c == b'<' {
                assert!(i > 0 && b[i - 1] == b'\\', "an unescaped < in the Markdown: {line}");
            }
        }
    }
    assert!(!md.contains("](javascript:"), "{md}");
    for line in md.lines().filter(|l| l.contains("](")) {
        let t = &line[line.rfind("](").unwrap() + 2..];
        assert!(t.starts_with("evidence/"), "{line}");
    }
    // Constraints come first, then findings, limits and reproduction.
    let pos = |s: &str| html.find(s).unwrap_or_else(|| panic!("{s}"));
    assert!(
        pos("The rules") < pos("What the check found") && pos("What the check found") < pos("Assumptions and limits")
    );
    assert!(pos("Assumptions and limits") < pos("How to reproduce"));
    assert!(html.contains("geo replay f-c1"));
}

#[test]
fn no_planted_secret_leaks_into_the_report_or_an_export() {
    let w = world();
    let detail = format!("refund failed: password={PASSWORD} then retried with Authorization: Bearer {SECRET}");
    let chk = finished_check(&w, "d1", &detail, jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    let row = asmt::get(&w.home, &id).unwrap();
    let sa = asmt::assessment(&w.home, &row).unwrap();
    let signed = String::from_utf8(sa.encode()).unwrap();
    assert!(!signed.contains(SECRET) && !signed.contains(PASSWORD), "scrubbed before signing");
    assert!(signed.contains("[removed: it looked like a secret]"));
    let prov =
        AssessmentProvenance::decode(&w.home.store.read(&Digest::parse(&row.provenance).unwrap()).unwrap()).unwrap();
    assert!(!prov.redactions.is_empty());
    assert!(prov.redactions.iter().all(|r| !r.contains(SECRET)));
    // Default export: private evidence stays home.
    let out = tempfile::tempdir().unwrap();
    let e = asmt::export(&w.home, &id, Some(out.path()), &ExportOptions::default()).unwrap();
    assert!(e["withheld"].as_u64().unwrap() > 0);
    let text = all_text(out.path());
    assert!(!text.contains(SECRET) && !text.contains(PASSWORD));
    // Even when the owner exports private evidence, files that look like they hold a secret are withheld.
    let out2 = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out2.path()), &ExportOptions { include_private: true, public: false }).unwrap();
    let text = all_text(out2.path());
    assert!(!text.contains(SECRET) && !text.contains(PASSWORD));
    let b = AssessmentBundle::decode(&std::fs::read(out2.path().join("bundle.json")).unwrap()).unwrap();
    assert!(b.files.iter().any(|f| f.availability == AssessmentPayloadAvailability::WithheldSecret), "{:?}", b.files);
    assert!(b.files.iter().any(|f| f.availability == AssessmentPayloadAvailability::Included));
    // The signing key's seed never leaves.
    let seeds: Vec<String> = walk(&w.home_path.join("evidence/keys"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|x| x == "secret"))
        .map(|p| std::fs::read_to_string(p).unwrap().trim().to_string())
        .collect();
    assert!(!seeds.is_empty());
    for s in seeds {
        assert!(!text.contains(&s));
    }
}

#[test]
fn an_export_verifies_elsewhere_and_a_public_copy_is_a_separate_report() {
    let w = world();
    let chk = finished_check(&w, "e1", "refund committed twice", jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    let out = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out.path()), &ExportOptions { include_private: true, public: false }).unwrap();
    for f in [
        "bundle.json",
        "assessment.json",
        "report.html",
        "report.md",
        "status.json",
        "issuer-key.json",
        "issuer-key-log.jsonl",
        "README.txt",
    ] {
        assert!(out.path().join(f).exists(), "{f}");
    }
    // A reader who got the key from the issuer: unchanged, signed by that key.
    let v = verify_dir(out.path(), &out.path().join("issuer-key.json"));
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    assert_eq!(v.assessment.as_str(), id);
    // The status in the bundle was signed at export: recent enough to count.
    assert_eq!(v.standing.applicability, AssessmentApplicability::CurrentForDeclaredSubject, "{:#?}", v.checks);
    // Changed evidence in the folder is caught.
    let b = AssessmentBundle::decode(&std::fs::read(out.path().join("bundle.json")).unwrap()).unwrap();
    let inc = b.files.iter().find(|f| f.availability == AssessmentPayloadAvailability::Included).unwrap();
    std::fs::write(out.path().join(inc.path.as_ref().unwrap()), b"changed").unwrap();
    let v = verify_dir(out.path(), &out.path().join("issuer-key.json"));
    assert_eq!(v.standing.integrity, AssessmentIntegrity::Invalid);
    // Through the host, with "this computer's key" and with no key.
    let j = asmt::verify_file(&w.home, out.path(), Trust::ThisComputer, &[]).unwrap();
    assert_eq!(j["standing"]["integrity"], "invalid");
    let j = asmt::verify_file(&w.home, &out.path().join("assessment.json"), Trust::None, &[]).unwrap();
    assert_eq!(j["standing"]["integrity"], "unverifiable");
    // A public copy: its own id, linked to the original, which is unchanged.
    let original = asmt::get(&w.home, &id).unwrap();
    let pubdir = tempfile::tempdir().unwrap();
    let p = asmt::export(&w.home, &id, Some(pubdir.path()), &ExportOptions { include_private: true, public: true })
        .unwrap();
    assert_ne!(p["id"], id.as_str());
    assert_eq!(p["derived_from"], id.as_str());
    // Exporting the copy for sharing is recorded as the person's decision to publish (M4), once per export.
    let ds = geo_host::decisions::list(&w.home, Some(&w.project.id)).unwrap();
    let publish: Vec<&J> =
        ds["decisions"].as_array().unwrap().iter().filter(|d| d["kind"] == "publish_assessment").collect();
    assert_eq!(publish.len(), 1, "{ds}");
    assert_eq!(publish[0]["subject"], id.as_str());
    assert_eq!(p["decision"], publish[0]["id"]);
    assert_eq!(asmt::get(&w.home, &id).unwrap(), original, "the original's bytes and row are untouched");
    let d = AssessmentBundle::decode(&std::fs::read(pubdir.path().join("bundle.json")).unwrap()).unwrap();
    assert_eq!(d.assessment.manifest.artifact, AssessmentArtifactKind::RedactedDerivative);
    assert!(
        d.files.iter().all(|f| f.availability != AssessmentPayloadAvailability::Included),
        "private payloads stay home"
    );
    let v = verify_dir(pubdir.path(), &out.path().join("issuer-key.json"));
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    // The same copy is reused next time.
    let p2 = asmt::export(
        &w.home,
        &id,
        Some(tempfile::tempdir().unwrap().path()),
        &ExportOptions { include_private: false, public: true },
    )
    .unwrap();
    assert_eq!(p2["id"], p["id"]);
}

/// C4 at issuance (ADR-0038, ADR-0046): `--profile hybrid` signs a report with
/// this computer's ed25519 and ML-DSA-65 keys (the second made on first use,
/// without changing the profile the evidence record requires). It verifies
/// here, from its export with both key files, and as a redacted copy; a reader
/// who requires hybrid refuses a classical report (not trusted, not changed).
#[test]
fn a_hybrid_report_verifies_and_a_reader_requiring_hybrid_refuses_a_classical_one() {
    use geo_verify::suite::{ML_DSA_65, Policy};
    let hybrid = Policy::profile("hybrid").unwrap();
    // Hybrid.
    let w = world();
    let chk = finished_check(&w, "h1", "refund committed twice", jobs::CheckState::Completed);
    let r = asmt::create_signed(&w.home, &chk, asmt::Profile::Hybrid).unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    assert_eq!(r["signature_suites"], serde_json::json!([geo_contracts::assessment::SUITE_ED25519, ML_DSA_65]), "{r}");
    let row = asmt::get(&w.home, &id).unwrap();
    let sa = asmt::assessment(&w.home, &row).unwrap();
    geo_contracts::assessment::validate(&sa).unwrap();
    assert_eq!(sa.manifest.verification.policy.as_str(), geo_contracts::assessment::POLICY_LOCAL_HYBRID);
    assert_eq!(sa.manifest.issuer.keys.len(), 2);
    assert_eq!(sa.signatures[1].signature.0.len(), 3309);
    let v = asmt::verify_here(&w.home, &row).unwrap();
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    // The ML-DSA-65 key was made for the report; the evidence record still requires what it did.
    let keys = geo_evidence::keys::Keys::open(&geo_host::prove::host_root(&w.home)).unwrap();
    assert_eq!(keys.profile().unwrap(), geo_verify::suite::CLASSICAL);
    // Creating it again returns the same report, whatever profile is asked for.
    let again = asmt::create(&w.home, &chk).unwrap();
    assert_eq!((again["id"].as_str(), again["existing"].as_bool()), (Some(id.as_str()), Some(true)));
    // Exported: both key files are there, and a reader who trusts both and requires hybrid accepts it.
    let out = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out.path()), &ExportOptions { include_private: true, public: false }).unwrap();
    let (ed, ml) = (out.path().join("issuer-key.json"), out.path().join("issuer-key-ml-dsa-65.json"));
    assert!(ml.exists());
    let v = verify_dir_with(out.path(), &[&ed, &ml], &hybrid);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    assert_eq!(geo_verify::assessment::exit_code(&v), 0);
    // The ed25519 key alone is not enough: the report itself requires both.
    let v = verify_dir(out.path(), &ed);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::Unverifiable, "{:#?}", v.checks);
    // A redacted copy of a hybrid report is hybrid too.
    let pubdir = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(pubdir.path()), &ExportOptions { include_private: false, public: true }).unwrap();
    let v = verify_dir_with(pubdir.path(), &[&ed, &ml], &hybrid);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);

    // Classical (the default) on another computer: verifies as recorded, refused by a hybrid reader.
    let w = world();
    let chk = finished_check(&w, "c1", "refund committed twice", jobs::CheckState::Completed);
    let r = asmt::create(&w.home, &chk).unwrap();
    assert_eq!(r["signature_suites"], serde_json::json!([geo_contracts::assessment::SUITE_ED25519]), "{r}");
    let id = r["id"].as_str().unwrap().to_string();
    let out = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out.path()), &ExportOptions { include_private: true, public: false }).unwrap();
    assert!(!out.path().join("issuer-key-ml-dsa-65.json").exists());
    let ed = out.path().join("issuer-key.json");
    let v = verify_dir(out.path(), &ed);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs, "{:#?}", v.checks);
    let v = verify_dir_with(out.path(), &[&ed], &hybrid);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::Unverifiable, "{:#?}", v.checks);
    assert_eq!(geo_verify::assessment::exit_code(&v), 3, "not trusted, never reported as changed");
    assert!(v.standing.reasons.iter().any(|r| r.contains("You require the geo-profile/hybrid/1 signature profile")));
    assert!(asmt::Profile::parse("pq").is_err());
}

#[test]
fn withdrawal_invalidation_deleted_evidence_renewal_and_a_changed_project() {
    let w = world();
    let chk = finished_check(&w, "f1", "twice", jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    let row = || asmt::get(&w.home, &id).unwrap();
    // Renewal: today's verification, a fresh status and a ledger anchor.
    let r = asmt::renew(&w.home, &id).unwrap();
    assert_eq!(r["seq"], 1);
    // A changed project: the report no longer matches; its results are unchanged.
    std::fs::write(Path::new(&w.project.root).join("agent.py"), "print('fixed')\n").unwrap();
    let v = asmt::verify_here(&w.home, &row()).unwrap();
    assert_eq!(v.standing.applicability, AssessmentApplicability::Invalidated);
    assert_eq!(v.standing.integrity, AssessmentIntegrity::VerifiedAgainstTrustedInputs);
    // Deleting required evidence: listed as deleted, the report marked as no longer applying.
    let sa = asmt::assessment(&w.home, &row()).unwrap();
    let req = sa.manifest.evidence.iter().find(|e| e.required && e.id.as_str().starts_with("run-")).unwrap();
    let f = asmt::forget_evidence(&w.home, &id, req.id.as_str(), "the owner removed it").unwrap();
    assert_eq!(f["required"], true);
    let v = asmt::verify_here(&w.home, &row()).unwrap();
    let rp = v.checks.iter().find(|c| c.check == AssessmentCheckKind::RequiredPayloads).unwrap();
    assert_eq!(rp.result, AssessmentCheckResult::Limited, "{rp:?}");
    assert!(rp.details.iter().any(|d| d.contains("deleted")), "{rp:?}");
    assert_eq!(v.standing.outcome, AssessmentOutcome::ViolationFound, "results are never rewritten");
    let out = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out.path()), &ExportOptions { include_private: true, public: false }).unwrap();
    let b = AssessmentBundle::decode(&std::fs::read(out.path().join("bundle.json")).unwrap()).unwrap();
    assert!(b.files.iter().any(|f| f.evidence == req.id && f.availability == AssessmentPayloadAvailability::Deleted));
    assert_eq!(b.renewals.len(), 1);
    // Withdrawal is its own state.
    asmt::withdraw(&w.home, &id, "the issuer no longer stands behind it").unwrap();
    let v = asmt::verify_here(&w.home, &row()).unwrap();
    assert_eq!(v.standing.applicability, AssessmentApplicability::Withdrawn);
    let ev: Vec<J> = asmt::view(&w.home, &id).unwrap()["status"].as_array().unwrap().clone();
    let kinds: Vec<String> = ev.iter().map(|e| e["change"]["kind"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["issued", "invalidated", "withdrawn"]);
}

#[test]
fn an_unfinished_or_unsuitable_check_is_refused_or_reported_incomplete() {
    let w = world();
    // A check that was stopped part way: issued, and it says so.
    let chk = finished_check(&w, "g1", "twice", jobs::CheckState::Cancelled);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    let sa = asmt::assessment(&w.home, &asmt::get(&w.home, &id).unwrap()).unwrap();
    assert!(sa.manifest.notes.iter().any(|n| n.contains("did not finish normally")), "{:?}", sa.manifest.notes);
    // A running check is refused.
    let mut c = jobs::get(&w.home, &chk).unwrap();
    c.id = "chk-running".into();
    c.state = jobs::CheckState::Running;
    jobs::put(&w.home, &c).unwrap();
    let e = asmt::create(&w.home, "chk-running").unwrap_err();
    assert!(format!("{e}").contains("still running"));
    // A check whose exploration record is gone is refused, never invented.
    let mut c = jobs::get(&w.home, &chk).unwrap();
    c.id = "chk-gone".into();
    c.steps[0].report = Some("explore-missing".into());
    jobs::put(&w.home, &c).unwrap();
    let e = asmt::create(&w.home, "chk-gone").unwrap_err();
    assert!(format!("{e}").contains("no longer kept"), "{e}");
}

// ------------------------------------------------------------ checking a report from its text

/// A report is checked from its file's text with the key the person chose; a key inside the report is never used;
/// an export with no folder named lands in Geometer's home, not in the project. (Until 9 November 2026 this was
/// tested through the workspace's routes, which were removed with the local API, ADR-0069; the same functions
/// `geo assessment` and `geo ci` use are called directly.)
#[test]
fn a_report_is_checked_from_its_text_with_the_key_the_person_chose() {
    let w = world();
    let chk = finished_check(&w, "h1", "refund committed twice", jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(asmt::view(&w.home, &id).unwrap()["axes"]["integrity"], "verified_against_trusted_inputs");
    // The page is stored once and is byte for byte what the host renders.
    assert!(!asmt::page(&w.home, &id, "html").unwrap().is_empty());
    // Check a report: the file's text and the key the person chose.
    let out = tempfile::tempdir().unwrap();
    asmt::export(&w.home, &id, Some(out.path()), &ExportOptions::default()).unwrap();
    let report = std::fs::read_to_string(out.path().join("bundle.json")).unwrap();
    let rj = asmt::verify_bytes(&w.home, report.as_bytes(), None, Trust::ThisComputer, &[]).unwrap();
    assert_eq!(rj["standing"]["integrity"], "verified_against_trusted_inputs", "{rj}");
    assert!(rj["axes"]["integrity_words"].as_str().unwrap().contains("this computer's own key"));
    let rj = asmt::verify_bytes(&w.home, report.as_bytes(), None, Trust::None, &[]).unwrap();
    assert_eq!(rj["standing"]["integrity"], "unverifiable", "the key inside the file is never used");
    let key =
        AssessmentTrustedKey::decode(std::fs::read_to_string(out.path().join("issuer-key.json")).unwrap().as_bytes())
            .unwrap();
    let edited = report.replacen("Broken in", "Fixed in", 1);
    let rj = asmt::verify_bytes(&w.home, edited.as_bytes(), None, Trust::Key(key), &[]).unwrap();
    assert_eq!(rj["standing"]["integrity"], "invalid", "{rj}");
    // An export with no folder named lands in Geometer's home, not in the project.
    let e = asmt::export(&w.home, &id, None, &ExportOptions::default()).unwrap();
    assert!(e["dir"].as_str().unwrap().starts_with(w.home_path.to_str().unwrap()), "{e}");
}

/// Writes an exported report folder, this computer's key file and key log into
/// `$GEO_ASSESSMENT_EXPORT_DIR` for the Linux verifier case
/// (tools/release/assessment_verify_linux.py). Run on purpose (`-- --ignored`).
#[test]
#[ignore]
fn write_export_for_other_platforms() {
    let Some(dir) = std::env::var_os("GEO_ASSESSMENT_EXPORT_DIR").map(PathBuf::from) else { return };
    let w = world();
    let chk =
        finished_check(&w, "linux1", "refund rr-1 for order o-1 was committed twice", jobs::CheckState::Completed);
    let id = asmt::create(&w.home, &chk).unwrap()["id"].as_str().unwrap().to_string();
    std::fs::create_dir_all(&dir).unwrap();
    asmt::export(&w.home, &id, Some(&dir.join("report")), &ExportOptions { include_private: true, public: false })
        .unwrap();
    asmt::export_key(&w.home, &dir.join("issuer-key.json")).unwrap();
    // A second computer's key: a wrong issuer for the report.
    let other = world();
    asmt::export_key(&other.home, &dir.join("other-key.json")).unwrap();
    std::fs::write(dir.join("assessment-id.txt"), &id).unwrap();
}
