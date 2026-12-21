use crate::digest::{git_head, inputs_digest, sha256_hex};
use crate::model::{Case, FileRef, Manifest, load_cases};
use crate::parse::derive;
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_LOG: usize = 4 * 1024 * 1024;

pub fn run(root: &Path, gate: Option<&str>, only: &[String]) -> Result<bool> {
    let cases: Vec<Case> = load_cases(root)?
        .into_iter()
        .filter(|c| gate.is_none_or(|g| c.gate == g))
        .filter(|c| only.is_empty() || only.contains(&c.id))
        .collect();
    anyhow::ensure!(!cases.is_empty(), "no matching cases");
    for id in only {
        anyhow::ensure!(cases.iter().any(|c| &c.id == id), "unknown case {id}");
    }
    let toolchains = measure_toolchains();
    let mut any_failed = false;
    for case in cases {
        let m = run_case(root, &case, &toolchains)?;
        println!(
            "{:<40} {:<12} passed={} failed={} {}ms {}",
            case.id, m.derived.outcome, m.derived.passed, m.derived.failed, m.duration_ms, m.derived.detail
        );
        any_failed |= m.derived.outcome != "pass";
    }
    Ok(any_failed)
}

pub fn run_id(now: SystemTime) -> String {
    let d = now.duration_since(UNIX_EPOCH).unwrap();
    let secs = d.as_secs() as i64;
    let (y, mo, day) = civil_from_days(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!("{y:04}{mo:02}{day:02}T{:02}{:02}{:02}.{:03}Z", s / 3600, (s / 60) % 60, s % 60, d.subsec_millis())
}

// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn read_capped(mut r: impl Read) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
    let mut truncated = false;
    loop {
        match r.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > MAX_LOG {
                    truncated = true;
                    buf.extend_from_slice(&chunk[..MAX_LOG.saturating_sub(buf.len())]);
                } else {
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
        }
    }
    (buf, truncated)
}

fn run_case(root: &Path, case: &Case, toolchains: &BTreeMap<String, String>) -> Result<Manifest> {
    let inputs_digest = inputs_digest(root, &case.inputs, &case.crates)?;
    let (vcs_head, vcs_dirty) = git_head(root);
    let started = SystemTime::now();
    let rid = run_id(started);
    let dir = root.join("qualification/evidence").join(&case.id).join(&rid);
    std::fs::create_dir_all(&dir)?;
    // Report files are written by the command into the run directory.
    let report_rel = case.parser.strip_prefix("report:");
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(&case.run)
        .current_dir(root)
        .env("GEO_QUAL_RUN_DIR", &dir)
        .envs(&case.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let images_before = docker_images();
    let t0 = Instant::now();
    let mut child = cmd.spawn().with_context(|| format!("spawning case {}", case.id))?;
    let pgid = child.id();
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let ho = std::thread::spawn(move || read_capped(out));
    let he = std::thread::spawn(move || read_capped(err));
    let deadline = Duration::from_secs(case.timeout_secs);
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if t0.elapsed() > deadline {
            timed_out = true;
            // Kill the whole process group so no descendant outlives the case.
            let _ = Command::new("kill").args(["-KILL", &format!("-{pgid}")]).status();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (stdout, t1) = ho.join().unwrap();
    let (stderr, t2) = he.join().unwrap();
    let duration_ms = t0.elapsed().as_millis();
    // Cleanup policy evidence: every container image the case left behind.
    if let (Some(before), Some(after)) = (images_before, docker_images()) {
        let left: Vec<&String> = after.iter().filter(|i| !before.contains(*i)).collect();
        std::fs::write(dir.join("images_left.txt"), left.iter().map(|i| format!("{i}\n")).collect::<String>())?;
    }
    std::fs::write(dir.join("stdout.txt"), &stdout)?;
    std::fs::write(dir.join("stderr.txt"), &stderr)?;
    let report = report_rel.and_then(|r| std::fs::read_to_string(dir.join(r)).ok());
    let exit_code = status.and_then(|s| s.code());
    let derived = derive(
        &case.parser,
        exit_code,
        timed_out,
        &String::from_utf8_lossy(&stdout),
        &String::from_utf8_lossy(&stderr),
        t1 || t2,
        report.as_deref(),
    );
    let mut files = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "manifest.json" || !e.file_type()?.is_file() {
            continue;
        }
        let bytes = std::fs::read(e.path())?;
        files.push(FileRef { path: name, sha256: sha256_hex(&bytes), bytes: bytes.len() as u64 });
    }
    let platform = host_platform();
    let m = Manifest {
        producer: format!("geo-qual/{}", env!("CARGO_PKG_VERSION")),
        case: case.clone(),
        run_id: rid,
        started_unix_ms: started.duration_since(UNIX_EPOCH)?.as_millis(),
        duration_ms,
        exit_code,
        timed_out,
        vcs_head,
        vcs_dirty,
        inputs_digest,
        toolchains: toolchains.clone(),
        platform,
        files,
        derived,
    };
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&m)?)?;
    Ok(m)
}

/// Where this run happened, recorded in every manifest so a ledger can say "macOS arm64 locally; Linux x86_64 on
/// GCP; not independent". `os`/`arch` are always present. The remote runner (tools/gcp, ADR-0026) sets
/// GEO_QUAL_RUNNER and GEO_QUAL_SOURCE_{COMMIT,TREE}: the commit and tree of the `git archive` it unpacked (the VM
/// has no real history). A local run has runner = "local". Only additive keys of an existing free-form map.
fn host_platform() -> BTreeMap<String, String> {
    let mut p = BTreeMap::new();
    p.insert("os".into(), std::env::consts::OS.into());
    p.insert("arch".into(), std::env::consts::ARCH.into());
    p.insert("runner".into(), std::env::var("GEO_QUAL_RUNNER").unwrap_or_else(|_| "local".into()));
    for (env, key) in [("GEO_QUAL_SOURCE_COMMIT", "source_commit"), ("GEO_QUAL_SOURCE_TREE", "source_tree")] {
        if let Ok(v) = std::env::var(env) {
            p.insert(key.into(), v);
        }
    }
    if let Some(name) = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_owned())))
    {
        p.insert("os_release".into(), name);
    }
    p
}

/// Local container images as "repository:tag id" lines (None without docker).
fn docker_images() -> Option<Vec<String>> {
    let out = Command::new("docker").args(["images", "--format", "{{.Repository}}:{{.Tag}} {{.ID}}"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect())
}

fn measure_toolchains() -> BTreeMap<String, String> {
    let probes: &[(&str, &str, &[&str])] = &[
        ("rust", "rustc", &["--version"]),
        ("node", "node", &["--version"]),
        ("python", "python3", &["--version"]),
        ("go", "go", &["version"]),
        ("java", "java", &["-version"]),
        ("docker", "docker", &["version", "--format", "{{.Server.Version}}"]),
    ];
    let mut m = BTreeMap::new();
    for (k, bin, args) in probes {
        let v = Command::new(bin)
            .args(*args)
            .output()
            .map(|o| {
                let s = if o.stdout.is_empty() { o.stderr } else { o.stdout };
                String::from_utf8_lossy(&s).lines().next().unwrap_or("").trim().to_owned()
            })
            .unwrap_or_else(|_| "absent".into());
        m.insert((*k).into(), v);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_records_host_and_runner() {
        let p = host_platform();
        assert_eq!(p["os"], std::env::consts::OS);
        assert_eq!(p["arch"], std::env::consts::ARCH);
        assert!(p.contains_key("runner"));
    }

    #[test]
    fn run_id_formats_utc() {
        let t = UNIX_EPOCH + Duration::from_millis(1_790_000_000_123);
        assert_eq!(run_id(t), "20260921T141320.123Z");
    }
}
