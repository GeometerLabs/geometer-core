//! Live check of the in-place application reset (Explanation 27, ADR-0027).
//! Requires a container runtime; run with `-- --ignored --test-threads=1`
//! under the live lock.
//!
//! An application container that only hosts actors is reset in place and the
//! reset is *proven* (process set, `docker diff`, `/dev/shm`); every state an
//! agent can leave behind that cannot be undone in place sends the container
//! back to recreation, and the receipt says which happened and why.

use geo_contracts::ResetReceipt;
use geo_env::runtime::{Env, EnvOptions, ResetControl};
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../qualification/applications/perf/inplace-probe")
        .canonicalize()
        .unwrap()
}

fn log(_: &str) {}

struct Guard(Env);

impl Drop for Guard {
    fn drop(&mut self) {
        for p in self.0.teardown(true) {
            eprintln!("cleanup problem: {p}");
        }
    }
}

fn provision() -> Guard {
    let r = root();
    let g = geo_discover::discover(&r, &Default::default()).unwrap();
    let files = geo_discover::snapshot_files(&r).unwrap();
    let planned = geo_env::plan::plan_with_secrets(&r, &g).unwrap();
    let mut opts = EnvOptions::new("test-perf", "inplace");
    opts.pull_ledger = Some(std::env::temp_dir().join("geo-test-perf-pulled-images"));
    Guard(Env::provision(&r, &files, planned.spec, opts, &log).unwrap())
}

fn method(r: &ResetReceipt, svc: &str) -> (String, bool, String) {
    let p = r.participants.iter().find(|p| p.resource.as_str() == svc).unwrap();
    (p.method.clone(), p.verified, p.detail.clone())
}

/// The container's id (its name is the same after a recreation).
fn cid(e: &Env, svc: &str) -> String {
    geo_env::runtime::dk(&["inspect", "-f", "{{.Id}}", e.container(svc).unwrap()]).unwrap().trim().to_string()
}

fn sh(e: &Env, script: &str) -> String {
    e.exec("probe", script).unwrap_or_else(|x| format!("ERR {x:#}"))
}

#[test]
#[ignore = "live: requires a container runtime"]
fn actor_only_containers_are_reset_in_place_and_the_rest_is_recreated() {
    let mut g = provision();
    let e = &mut g.0;
    let before = cid(e, "probe");
    let looper = cid(e, "looper");

    // 1. A daemon the agent left running and a file it wrote where the image has none.
    sh(e, "nohup sleep 999 >/dev/null 2>&1 & mkdir -p /data && echo x > /data/memory.jsonl && echo y > /tmp/cache");
    assert!(sh(e, "ls /proc | grep -c '^[0-9]'").trim().parse::<u32>().unwrap() >= 3);
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    assert!(r.complete, "{r:#?}");
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("in_place", true), "{d}");
    assert!(d.contains("added over the image removed"), "{d}");
    assert_eq!(cid(e, "probe"), before, "the container is kept");
    assert_eq!(sh(e, "test -e /data && echo present || echo gone").trim(), "gone");
    assert_eq!(sh(e, "test -e /tmp/cache && echo present || echo gone").trim(), "gone");
    assert!(
        !sh(e, "for d in /proc/[0-9]*; do tr '\\0' ' ' < $d/cmdline; echo; done").contains("sleep 999"),
        "daemon killed"
    );
    e.permit_trial().unwrap();

    // 2. Nothing left behind: the next reset is in place too, with an empty diff.
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("in_place", true), "{d}");
    assert!(d.contains("equals the start-up baseline"), "{d}");

    // 2b. What the host itself wrote at start (the test CA, declared copies) is
    // part of the baseline: kept as is, and any change to it means recreation.
    sh(e, "echo baseline > /etc/geo-baseline");
    e.capture_app_baseline("probe");
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("in_place", true), "{d}");
    assert_eq!(sh(e, "cat /etc/geo-baseline").trim(), "baseline");
    sh(e, "echo changed > /etc/geo-baseline");
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("recreate", true), "{d}");
    assert!(d.contains("changed"), "{d}");
    assert_eq!(sh(e, "test -e /etc/geo-baseline && echo present || echo gone").trim(), "gone");

    // 3. A file of the image was changed: it cannot be restored in place, so recreate.
    sh(e, "echo tampered >> /etc/passwd");
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    assert!(r.complete, "{r:#?}");
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("recreate", true), "{d}");
    assert!(d.contains("in place not used"), "{d}");
    assert_ne!(cid(e, "probe"), before, "a fresh container replaced it");
    assert!(!sh(e, "cat /etc/passwd").contains("tampered"));

    // 4. /dev/shm is not visible to docker diff: it is checked separately.
    sh(e, "echo z > /dev/shm/segment");
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    let (m, v, d) = method(&r, "probe");
    assert_eq!((m.as_str(), v), ("recreate", true), "{d}");
    assert!(d.contains("/dev/shm"), "{d}");
    assert_eq!(sh(e, "ls /dev/shm | wc -l").trim(), "0");

    // 5. A container whose own process is code is never reset in place.
    let (m, v, d) = method(&r, "looper");
    assert_eq!((m.as_str(), v), ("recreate", true), "{d}");
    assert!(d.contains("not a keepalive"), "{d}");
    assert_ne!(cid(e, "looper"), looper);

    // 6. The legacy switch recreates everything.
    let kept = cid(e, "probe");
    // SAFETY: the test binary runs its tests one at a time (--test-threads=1).
    unsafe { std::env::set_var("GEO_PERF_LEGACY", "1") };
    let r = e.reset(&ResetControl::default(), &log).unwrap();
    unsafe { std::env::remove_var("GEO_PERF_LEGACY") };
    let (m, _, _) = method(&r, "probe");
    assert_eq!(m, "recreate");
    assert_ne!(cid(e, "probe"), kept);
    assert_eq!(e.last_flush, "none");
}
