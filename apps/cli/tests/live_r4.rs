//! Live R4 CLI slice: `geo explore` finds the lost-reply double refund in the
//! TypeScript and Python agents, `geo replay` reproduces it from a clean
//! reset with the recorded tape. (The local API that used to serve the same store, `geo open`, was removed on
//! 9 November 2026, ADR-0069.)

use serde_json::Value as J;
use std::path::PathBuf;
use std::process::Command;

fn geo(home: &std::path::Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home").arg(home);
    c.env("GEO_PULL_LEDGER", std::env::temp_dir().join(format!("geo-test-r4-cli-ledger-{}", std::process::id())));
    c
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r4/refund-agent")
}

#[test]
#[ignore = "live: requires a container runtime"]
fn explore_and_replay_on_the_refund_agents() {
    let home = tempfile::tempdir().unwrap();
    let out = geo(home.path()).args(["explore", "--json"]).arg(fixture()).output().unwrap();
    eprintln!("{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "approved findings fail the command");
    let r: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["safe_test"]["claim"], true);
    let findings = r["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 2, "one lost-reply double refund per agent: {findings:#?}");
    for f in findings {
        assert_eq!(f["rule"], "refund-at-most-once");
        assert_eq!(f["intent"], "approved_rule");
        assert_eq!(f["replay"]["faults"][0]["decision"], "fault-drop-response");
    }
    let baselines: Vec<&J> = r["trials"].as_array().unwrap().iter().filter(|t| t["label"] == "baseline").collect();
    assert_eq!(baselines.len(), 2);
    for b in baselines {
        assert!(b["checks"].as_array().unwrap().iter().all(|c| c["verdict"] != "violated"), "{b}");
    }
    // The unused second account's candidate template is reported as not exercised.
    let nx: Vec<&str> =
        r["coverage"]["rules_not_exercised"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
    assert!(nx.contains(&"candidate.payments-eu.refund.at-most-once"), "{nx:?}");
    assert!(r["unsupported"].as_array().unwrap().iter().any(|u| u["mode"] == "prove"));
    // Source/runtime parity: everything each agent reached was found statically.
    let parity = r["parity"].as_array().unwrap();
    assert_eq!(parity.len(), 2);
    for p in parity {
        assert_eq!(p["discovered_as_agent"], true, "{p}");
        assert!(p["reached_but_not_discovered"].as_array().unwrap().is_empty(), "{p}");
        let seen: Vec<&str> = p["observed"].as_array().unwrap().iter().filter_map(|x| x.as_str()).collect();
        assert!(seen.contains(&"payments") && seen.contains(&"model"), "{p}");
    }
    // The finding's trace: a refund whose reply was lost, a retry, two effects of one intent.
    let ft = r["trials"].as_array().unwrap().iter().find(|t| t["id"] == findings[0]["trial"]).unwrap();
    let refund: Vec<&str> = ft["trace"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["op"] == "payments.refund")
        .map(|s| s["phase"].as_str().unwrap())
        .collect();
    assert_eq!(refund, ["dispatched", "unknown_outcome", "dispatched", "completed"], "{ft}");
    let effects = ft["trace"]["effects"].as_array().unwrap();
    assert_eq!(effects.len(), 2);
    assert!(
        effects
            .iter()
            .all(|e| e["status"] == "committed" && e["strength"] == "proven" && e["intent"] == effects[0]["intent"])
    );
    assert!(r["cleanup_problems"].as_array().unwrap().is_empty());

    let fid = findings[0]["id"].as_str().unwrap();
    let rep = geo(home.path()).args(["replay", fid, "--json"]).output().unwrap();
    eprintln!("{}", String::from_utf8_lossy(&rep.stderr));
    let rj: J = serde_json::from_slice(&rep.stdout).unwrap();
    assert_eq!(rj["reproduction"], "property_reproduced", "{rj:#}");
    assert_eq!(rep.status.code(), Some(0));
    assert!(rj["divergences"].as_array().unwrap().is_empty());
}
