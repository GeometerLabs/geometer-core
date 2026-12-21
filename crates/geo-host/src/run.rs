//! Run a project's own tests (plan R2): discover, group targets by toolchain
//! image, and for each group create one sandbox, run install targets with the
//! network connected, disconnect and verify, run test targets with deadlines,
//! import results, detect leaked processes, record everything in the store
//! and tear the sandbox down. Blocked targets and gaps stay in the report.

use crate::home::Home;
use crate::results;
use crate::sandbox::{CreateSpec, Limits, Sandbox};
use anyhow::Result;
use geo_contracts::*;
use geo_discover::{Decisions, discover, snapshot_files};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct RunOptions {
    pub install_timeout: Duration,
    pub test_timeout: Duration,
    pub limits: Limits,
    /// Only run test targets whose id contains one of these (empty = all).
    pub only: Vec<String>,
    /// Put protocol gateways in front of backing services that have one and
    /// record what crosses them (R4). Tests see the same bindings either way.
    pub observe: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            install_timeout: Duration::from_secs(900),
            test_timeout: Duration::from_secs(900),
            limits: Limits::default(),
            only: vec![],
            observe: false,
        }
    }
}

pub struct RunReport {
    pub campaign: String,
    pub graph: ProjectGraph,
    pub runs: Vec<TargetRun>,
    /// Targets that were not executed, with the reason.
    pub skipped: Vec<(Id, String)>,
    pub cancelled: bool,
    /// Per observed service, when the run observed boundaries.
    pub observation: Vec<ServiceObservation>,
}

/// What a boundary observer saw during a run, and whether that evidence is complete.
#[derive(Debug, Clone, Default)]
pub struct ServiceObservation {
    pub service: String,
    pub adapter: Option<String>,
    pub statements: usize,
    pub committed: usize,
    pub aborted: usize,
    pub unknown: usize,
    pub transactions_committed: usize,
    pub transactions_rolled_back: usize,
    pub dropped: u64,
    pub rejected: Vec<String>,
    pub disconnected: bool,
}

impl ServiceObservation {
    pub fn complete(&self) -> bool {
        self.adapter.is_some() && self.dropped == 0 && self.rejected.is_empty()
    }
}

fn summarize(obs: &[Observation], health: Vec<(String, geo_env::gateway::Health)>) -> Vec<ServiceObservation> {
    health
        .into_iter()
        .map(|(svc, h)| {
            let src = format!("pg-gateway.{svc}");
            let mine: Vec<&Observation> = obs.iter().filter(|o| o.source.as_str() == src).collect();
            let owned: Vec<Observation> = mine.iter().map(|o| (*o).clone()).collect();
            // Writes resolved against transaction outcomes and savepoints.
            let effects = geo_rules::effects::resolve(&owned, &Default::default());
            let writes = |st: geo_rules::effects::Status| effects.iter().filter(|e| e.status == st).count();
            let ends = ["begin", "commit", "rollback", "rollback_to_savepoint", "savepoint", "release"];
            let statements =
                mine.iter().filter(|o| o.op.boundary == Boundary::Sql && !ends.contains(&o.op.name.as_str())).count();
            ServiceObservation {
                service: svc,
                adapter: h.manifest.map(|m| format!("{} {}", m.id, m.version)),
                statements,
                committed: writes(geo_rules::effects::Status::Committed) + writes(geo_rules::effects::Status::NoOp),
                aborted: writes(geo_rules::effects::Status::Aborted),
                unknown: writes(geo_rules::effects::Status::Unknown),
                transactions_committed: mine
                    .iter()
                    .filter(|o| o.op.name == "commit" && o.phase == Phase::Committed)
                    .count(),
                transactions_rolled_back: mine.iter().filter(|o| o.op.name == "rollback").count(),
                dropped: h.dropped,
                rejected: h.rejected,
                disconnected: h.disconnected,
            }
        })
        .collect()
}

impl RunReport {
    pub fn failed_cases(&self) -> usize {
        self.runs
            .iter()
            .flat_map(|r| &r.cases)
            .filter(|c| matches!(c.outcome, TestOutcome::Failed | TestOutcome::Errored))
            .count()
    }
    pub fn all_complete(&self) -> bool {
        self.runs.iter().all(|r| r.complete && r.execution == ExecutionState::Completed)
    }
}

pub fn load_decisions(home: &Home, root: &Path) -> Result<Decisions> {
    let mut d = Decisions::default();
    let key = root.to_string_lossy().to_string();
    for (k, v) in home.store.list_kv("decisions")? {
        // key = "<root>\u{1f}<module>\u{1f}<subject>"
        let mut parts = k.splitn(3, '\u{1f}');
        if let (Some(r), Some(m), Some(s)) = (parts.next(), parts.next(), parts.next())
            && r == key
        {
            d.choices.insert((m.into(), s.into()), String::from_utf8_lossy(&v).into());
        }
    }
    Ok(d)
}

pub fn remember_decision(home: &Home, root: &Path, module: &str, subject: &str, choice: &str) -> Result<()> {
    let k = format!("{}\u{1f}{module}\u{1f}{subject}", root.to_string_lossy());
    home.store.put_kv("decisions", &k, choice.as_bytes())?;
    Ok(())
}

/// The informative part of a failure's output: the first lines that name an
/// exception or error (stack traces bury the cause far from the tail) plus
/// the last few lines.
fn failure_excerpt(stdout: &[u8], stderr: &[u8]) -> String {
    let text = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr));
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let causes: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            l.contains("Exception")
                || l.contains("Error")
                || l.starts_with("error")
                || l.starts_with("Caused by")
                || l.contains("What went wrong")
        })
        .filter(|l| !l.starts_with("at "))
        .take(3)
        .collect();
    let tail = &lines[lines.len().saturating_sub(4)..];
    let mut out: Vec<&str> = causes;
    out.push("...");
    out.extend(tail.iter().copied());
    out.join(" | ").chars().take(1200).collect()
}

/// Marks a note saying the project's own test command could not run in the sandbox (its environment is
/// missing something), as opposed to running and failing.
pub const COULDNT_RUN: &str = "couldn't run: ";

/// A test command that exits non-zero quickly, wrote no per-test report and whose output points at the
/// environment (missing browser, binary, module, shared library, display or network service) did not test
/// the project's code. Returns the plain reason. Real failures keep their per-test reports, and output that
/// names an assertion is never treated as the environment.
pub fn environment_failure(stdout: &[u8], stderr: &[u8], took: Duration) -> Option<String> {
    if took > Duration::from_secs(60) {
        return None;
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr));
    // A relative import that cannot be found is a bug in the project; "404: Not Found" is an answer, not a missing program.
    let mut lower = text.to_lowercase();
    for noise in [
        "cannot find module './",
        "cannot find module '../",
        "cannot find module '/",
        "404: not found",
        "404 not found",
    ] {
        lower = lower.replace(noise, "");
    }
    if ["assertionerror", "assertion failed", "expect(received)", "expected:", "tests failed", "failed tests"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return None;
    }
    let rules: [(&[&str], &str); 7] = [
        (
            &["executable doesn't exist at", "npx playwright install", "playwright install", "browsertype.launch"],
            "the test browser (for example Playwright's) is not installed in the sandbox",
        ),
        (
            &["host system is missing dependencies", "missing x server", "error while loading shared libraries"],
            "the sandbox lacks a system library or display the tests need",
        ),
        (
            &["cannot find module", "err_module_not_found", "modulenotfounderror", "no module named"],
            "a module the tests import is not installed",
        ),
        (
            &[
                ": command not found",
                ": not found",
                "executable file not found",
                "enoent: no such file or directory, spawn",
            ],
            "a program the test command runs is not installed",
        ),
        (
            &["econnrefused", "connection refused", "enotfound", "getaddrinfo", "eai_again", "could not resolve host"],
            "a network service or host the tests connect to could not be reached",
        ),
        (&["eacces", "permission denied"], "the sandbox refused a permission the tests need"),
        (&["enospc", "no space left on device"], "the sandbox ran out of disk space"),
    ];
    rules.iter().find(|(needles, _)| needles.iter().any(|n| lower.contains(n))).map(|(_, why)| (*why).to_string())
}

/// Test cases that did not run because the sandbox lacks a module they import (an optional extra, a voice or GPU
/// library), taken out of the cases so that they are neither failures nor problems of the project. A case counts
/// when its message says a module is not installed (`ModuleNotFoundError: No module named 'x'`, which pytest also
/// reports for a test file that fails to load) and `x` is not the project's own (a directory or file of the project
/// root or of its `src`): that is a mistake of the project or of its install, not an optional extra. `cannot import
/// name` is a change in a library's API, not a missing one, and stays a failure. Returns the cases that remain and,
/// when any were taken out, the reason for the target's notes.
pub fn without_missing_modules(cases: Vec<TestCase>, root: &Path) -> (Vec<TestCase>, Option<String>) {
    // The top-level name in `No module named 'a.b'`.
    let missing = |m: &str| -> Option<String> {
        let rest = &m[m.find("No module named '")? + "No module named '".len()..];
        let name = rest[..rest.find('\'')?].split('.').next()?.to_string();
        (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some(name)
    };
    // The project's own: a package or module of that name anywhere in the project (a few levels down, outside
    // dependency and build folders), which is then a mistake of the project or of its install, not an optional extra.
    fn has(dir: &Path, m: &str, depth: usize) -> bool {
        if dir.join(m).join("__init__.py").is_file() || dir.join(format!("{m}.py")).is_file() {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            e.path().is_dir()
                && !n.starts_with('.')
                && !matches!(n.as_str(), "node_modules" | "venv" | "site-packages" | "dist" | "build" | "__pycache__")
                && has(&e.path(), m, depth - 1)
        })
    }
    let own = |m: &str| has(root, m, 6);
    let mut kept = vec![];
    let mut modules: std::collections::BTreeSet<String> = Default::default();
    let mut skipped = 0usize;
    for c in cases {
        let found = matches!(c.outcome, TestOutcome::Failed | TestOutcome::Errored)
            .then(|| c.message.as_deref())
            .flatten()
            .filter(|m| m.contains("ModuleNotFoundError") || m.contains("ImportError"))
            .and_then(missing)
            .filter(|m| !own(m));
        match found {
            Some(m) => {
                modules.insert(m);
                skipped += 1;
            }
            None => kept.push(c),
        }
    }
    if skipped == 0 {
        return (kept, None);
    }
    let list: Vec<String> = modules.into_iter().collect();
    let why = format!(
        "the module{} {} {} not installed in the sandbox ({skipped} test{} could not load)",
        if list.len() == 1 { "" } else { "s" },
        list.join(", "),
        if list.len() == 1 { "is" } else { "are" },
        if skipped == 1 { "" } else { "s" },
    );
    (kept, Some(why))
}

/// The reason in a target's notes, if its test command could not run (see [`COULDNT_RUN`]).
pub fn couldnt_run<'a>(notes: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    notes.into_iter().find_map(|n| n.strip_prefix(COULDNT_RUN))
}

/// Attempts for prepare-phase targets (dependency downloads).
pub const INSTALL_ATTEMPTS: u32 = 3;

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
}

fn import(sb: &Sandbox, t: &Target, exec: &crate::docker::Exec) -> (Vec<TestCase>, bool, Vec<String>) {
    let mut cases = vec![];
    let mut complete = true;
    let mut notes = vec![];
    for spec in &t.reports {
        let (kind, arg) = spec.split_once(':').unwrap_or((spec.as_str(), ""));
        match kind {
            "junit" | "trx" | "jest-json" => match sb.read_file(arg) {
                Some(xml) => match match kind {
                    "junit" => results::junit(&xml),
                    "trx" => results::trx(&xml),
                    _ => results::jest_json(&xml),
                } {
                    Ok(c) => cases.extend(c),
                    Err(e) => {
                        complete = false;
                        notes.push(format!("report {arg} unparsable: {e}"));
                    }
                },
                None => {
                    complete = false;
                    notes.push(format!("report {arg} was not produced"));
                }
            },
            "junit-glob" => {
                let files = sb.find(arg);
                if files.is_empty() {
                    complete = false;
                    notes.push(format!("no report files match {arg}"));
                }
                for f in files {
                    match sb.read_file(&f).map(|x| results::junit(&x)) {
                        Some(Ok(c)) => cases.extend(c),
                        _ => {
                            complete = false;
                            notes.push(format!("report {f} unreadable"));
                        }
                    }
                }
            }
            "go-json" => {
                let p = results::go_json(&exec.stdout);
                complete &= p.complete;
                notes.extend(p.notes);
                cases.extend(p.cases);
            }
            "libtest" => {
                let p = results::libtest(&exec.stdout);
                complete &= p.complete;
                cases.extend(p.cases);
            }
            "unittest" => {
                let p = results::unittest(&exec.stderr);
                complete &= p.complete;
                cases.extend(p.cases);
            }
            "jest-summary" => match results::jest_summary(&exec.stdout, &exec.stderr) {
                Some(s) => notes.push(format!("aggregate only: {s}")),
                None => {
                    complete = false;
                    notes.push("no jest summary found".into());
                }
            },
            _ => notes.push("per-test results not available for this target (exit status only)".into()),
        }
    }
    if exec.truncated {
        complete = false;
        notes.push("output truncated at capture limit".into());
    }
    (cases, complete, notes)
}

/// Run all discovered test targets of the project at `root`.
pub fn run_tests(
    home: &Home,
    root: &Path,
    opts: &RunOptions,
    cancel: &AtomicBool,
    log: &dyn Fn(&str),
) -> Result<RunReport> {
    let root = root.canonicalize()?;
    let decisions = load_decisions(home, &root)?;
    let graph = discover(&root, &decisions)?;
    let files = snapshot_files(&root)?;
    let campaign = format!("run-{}", now_ms());
    // Announced first, so a check can match the containers this run starts while it runs.
    log(&format!("run id {campaign}"));
    let store = &home.store;
    store.create_campaign(&campaign, Some(&Digest::parse(graph.revision.digest.as_str()).unwrap()))?;
    let graph_d = store.publish(&graph.encode(), "project_graph")?;
    store.attach(&format!("campaign:{campaign}"), "project_graph", &graph_d)?;
    for st in [CampaignState::Resolved, CampaignState::Preparing, CampaignState::Running] {
        store.transition(&campaign, st)?;
    }
    // Group modules by image; install targets of a group run before its tests.
    let module_image: BTreeMap<&Id, &str> = graph.modules.iter().map(|m| (&m.id, m.toolchain.image.as_str())).collect();
    let mut groups: BTreeMap<String, Vec<&Target>> = BTreeMap::new();
    let mut skipped = vec![];
    for t in &graph.targets {
        if !matches!(
            t.kind,
            TargetKind::Install | TargetKind::Generate | TargetKind::Migrate | TargetKind::Seed | TargetKind::Test
        ) {
            continue;
        }
        if t.kind == TargetKind::Test
            && !opts.only.is_empty()
            && !opts.only.iter().any(|o| t.id.as_str().contains(o.as_str()))
        {
            continue;
        }
        let Some(img) = module_image.get(&t.module) else { continue };
        groups.entry(img.to_string()).or_default().push(t);
    }
    // Services the project's migrate/seed/test targets need: provisioned once
    // for the run on an internal trial network and removed afterwards
    // (containers, network and any images pulled for them).
    let needed: Vec<String> = graph
        .targets
        .iter()
        .flat_map(|t| t.needs.iter())
        .filter_map(|n| n.strip_prefix("service:").map(String::from))
        .collect();
    let service_modules: Vec<&Id> =
        graph.targets.iter().filter(|t| t.needs.iter().any(|n| n.starts_with("service:"))).map(|t| &t.module).collect();
    let mut env: Option<geo_env::runtime::Env> = None;
    let mut env_bindings: Vec<(String, String)> = vec![];
    let mut env_block: Option<String> = None;
    let mut env_notes: Vec<String> = vec![];
    if !needed.is_empty() {
        match service_env(home, &root, &files, &graph, &campaign, &needed, opts.observe, log) {
            Ok((e, b)) => {
                env_notes.push(format!(
                    "services on internal network {}: {}; bindings: {}",
                    e.state.network,
                    e.spec.services.iter().map(|s| format!("{} ({})", s.id, s.image)).collect::<Vec<_>>().join(", "),
                    b.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")
                ));
                env_bindings = b;
                env = Some(e);
            }
            Err(e) => env_block = Some(format!("required services could not be provisioned: {e:#}")),
        }
    }
    let mut runs = vec![];
    let mut cancelled = false;
    for (gi, (image, targets)) in groups.iter().enumerate() {
        let tests: Vec<&&Target> = targets.iter().filter(|t| t.kind == TargetKind::Test).collect();
        if tests.is_empty() {
            continue;
        }
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            tests.iter().for_each(|t| skipped.push((t.id.clone(), "cancelled before start".into())));
            continue;
        }
        let installs: Vec<&&Target> =
            targets.iter().filter(|t| matches!(t.kind, TargetKind::Install | TargetKind::Generate)).collect();
        let setup: Vec<&&Target> =
            targets.iter().filter(|t| matches!(t.kind, TargetKind::Migrate | TargetKind::Seed)).collect();
        let network = if installs.is_empty() { NetworkPolicy::None } else { NetworkPolicy::PrepareOnly };
        log(&format!(
            "[{}/{}] sandbox {image} ({} install, {} test target(s), network {})",
            gi + 1,
            groups.len(),
            installs.len(),
            tests.len(),
            network.as_str()
        ));
        let trial = format!("{campaign}-t{gi}");
        store.start_trial(&trial, &campaign, gi as u64 + 1)?;
        // Creating the sandbox can take minutes (an image download, a large project copied in): say so.
        log(&format!(
            "  preparing the sandbox: {image} (downloaded first if it is not on this computer), then the project's {} file(s) copied in",
            files.len()
        ));
        let t_create = std::time::Instant::now();
        let mut sb = match Sandbox::create(CreateSpec {
            host_id: &home.host_id,
            kind: "run",
            owner: &campaign,
            image,
            network,
            mode: SessionMode::Campaign,
            limits: opts.limits.clone(),
            root: &root,
            files: &files,
            revision: graph.revision.clone(),
            main: vec!["sleep".into(), "infinity".into()],
            tty: false,
            pull_ledger: Some(&home.pull_ledger()),
        }) {
            Ok(sb) => {
                log(&format!("    → ready in {}", took_words(t_create.elapsed())));
                sb
            }
            Err(e) => {
                log(&format!("    → could not be created after {}: {e:#}", took_words(t_create.elapsed())));
                tests.iter().for_each(|t| skipped.push((t.id.clone(), format!("sandbox could not be created: {e:#}"))));
                store.invalidate_trial(&trial, "sandbox creation failed")?;
                continue;
            }
        };
        let mut blocked: Option<String> = None;
        let mut install_retries: Vec<String> = vec![];
        let mut sorted_installs = installs.clone();
        sorted_installs.sort_by_key(|t| (t.kind == TargetKind::Generate, t.cwd.matches('/').count()));
        // Dependency cache: the same image, install recipe and project revision
        // restore a previous install instead of downloading again. Generators
        // are never cached (they may read service bindings).
        let mut cache_note: Option<String> = None;
        let mut cache_key: Option<String> = None;
        let mut restored = false;
        if crate::depcache::enabled()
            && !sorted_installs.is_empty()
            && sorted_installs.iter().all(|t| t.kind == TargetKind::Install)
        {
            let recipe: Vec<String> =
                sorted_installs.iter().map(|t| format!("{}|{}|{}", t.id, t.cwd, t.command.join("\u{1f}"))).collect();
            let k = crate::depcache::key(
                sb.image_digest.as_deref().unwrap_or(image),
                &recipe,
                graph.revision.digest.as_str(),
            );
            if let Some((path, len)) = crate::depcache::lookup(&k) {
                let t0 = std::time::Instant::now();
                match sb.restore_install(&path) {
                    Ok(()) => {
                        restored = true;
                        let m = format!(
                            "dependency cache: restored {} MB in {} ms instead of running {} install target(s) (key {}); GEO_DEP_CACHE=0 turns it off",
                            len >> 20,
                            t0.elapsed().as_millis(),
                            sorted_installs.len(),
                            &k[..12]
                        );
                        log(&format!("  {m}"));
                        cache_note = Some(m);
                    }
                    Err(e) => log(&format!("  dependency cache entry unusable ({e:#}); installing")),
                }
            } else {
                let _ = sb.mark_install_start();
            }
            cache_key = Some(k);
        }
        if restored {
            sorted_installs.clear();
        }
        let ran_installs = !sorted_installs.is_empty();
        for t in sorted_installs {
            log(&format!("  install {} ({})", t.id, t.command.join(" ")));
            // Prepare steps (dependency downloads) are retried: a failed download
            // is an infrastructure failure, not an application result. Every
            // attempt's log is kept.
            let mut attempt = 1;
            let r = loop {
                // Generators read project configuration that may require the
                // service bindings (e.g. Prisma's config needs DATABASE_URL) even
                // though they do not connect.
                let env_for = if t.kind == TargetKind::Generate { env_bindings.as_slice() } else { &[] };
                let r = sb.exec(&t.command, &t.cwd, env_for, opts.install_timeout, cancel)?;
                let d =
                    store.publish(&[&r.stdout[..], b"\n--- stderr ---\n", &r.stderr[..]].concat(), "install_log")?;
                store.attach(&format!("trial:{trial}"), &format!("install:{}:attempt-{attempt}", t.id), &d)?;
                // Only dependency installation is retried (downloads fail
                // transiently); a generator failing is deterministic.
                if r.cancelled
                    || r.timed_out
                    || r.exit_code == Some(0)
                    || attempt == INSTALL_ATTEMPTS
                    || t.kind != TargetKind::Install
                {
                    break r;
                }
                // Back off: registries rate-limit bursts, so an immediate retry
                // tends to hit the same limit (measured with the Gradle wrapper).
                let wait = Duration::from_secs(15 * 3u64.pow(attempt - 1));
                log(&format!(
                    "  install {} failed (exit {:?}); retrying in {}s ({}/{INSTALL_ATTEMPTS})",
                    t.id,
                    r.exit_code,
                    wait.as_secs(),
                    attempt + 1
                ));
                std::thread::sleep(wait);
                install_retries
                    .push(format!("install {} attempt {attempt} failed with exit {:?}; retried", t.id, r.exit_code));
                attempt += 1;
            };
            log(&format!("    → {}", exec_words(&r)));
            if r.cancelled {
                cancelled = true;
                blocked = Some("cancelled during install".into());
                break;
            }
            if r.timed_out || r.exit_code != Some(0) {
                let tail = failure_excerpt(&r.stdout, &r.stderr);
                blocked = Some(format!(
                    "install target {} {} ({tail})",
                    t.id,
                    if r.timed_out { "timed out".to_string() } else { format!("exited {:?}", r.exit_code) }
                ));
                break;
            }
        }
        // A successful install with a key and no restore is stored for the next run.
        if ran_installs
            && blocked.is_none()
            && let Some(k) = &cache_key
        {
            let tmp = crate::depcache::temp_path(k);
            let _ = std::fs::create_dir_all(crate::depcache::root());
            match sb.capture_install(&tmp).and_then(|_| crate::depcache::store(k, &tmp)) {
                Ok(len) => {
                    let m = format!("dependency cache: stored {} MB for the next run (key {})", len >> 20, &k[..12]);
                    log(&format!("  {m}"));
                    cache_note = Some(m);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    log(&format!("  dependency cache: not stored ({e:#})"));
                }
            }
        }
        let mut group_notes = install_retries.clone();
        group_notes.extend(cache_note);
        if blocked.is_none()
            && let Err(e) = sb.drop_to_test_user()
        {
            blocked = Some(format!("could not hand the workspace to the unprivileged test user: {e:#}"));
        }
        if blocked.is_none() && sb.network_connected {
            match sb.disconnect_network() {
                Ok(n) => group_notes.push(n),
                Err(e) => blocked = Some(format!("network could not be isolated for tests: {e:#}")),
            }
        }
        let group_needs_services = targets.iter().any(|t| service_modules.contains(&&t.module));
        if blocked.is_none() && group_needs_services {
            match (&env, &env_block) {
                (Some(e), _) => match sb.connect_network(&e.state.network) {
                    Ok(()) => group_notes.extend(env_notes.iter().cloned()),
                    Err(err) => blocked = Some(format!("could not join the service network: {err:#}")),
                },
                (None, Some(why)) => blocked = Some(why.clone()),
                (None, None) => {}
            }
        }
        // Migrations and seeds: the project's own commands against the fresh services.
        let mut ordered_setup = setup.clone();
        ordered_setup.sort_by_key(|t| (t.kind == TargetKind::Seed, t.cwd.matches('/').count()));
        for t in ordered_setup {
            if blocked.is_some() {
                break;
            }
            log(&format!("  {} {} ({})", t.kind.as_str(), t.id, t.command.join(" ")));
            let r = sb.exec_as(
                Some(crate::sandbox::TEST_USER),
                &t.command,
                &t.cwd,
                &env_bindings,
                opts.install_timeout,
                cancel,
            )?;
            log(&format!("    → {}", exec_words(&r)));
            let d = store.publish(&[&r.stdout[..], b"\n--- stderr ---\n", &r.stderr[..]].concat(), "setup_log")?;
            store.attach(&format!("trial:{trial}"), &format!("{}:{}", t.kind.as_str(), t.id), &d)?;
            if r.cancelled {
                cancelled = true;
                blocked = Some("cancelled during setup".into());
            } else if r.timed_out || r.exit_code != Some(0) {
                let text = format!("{}\n{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
                let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                blocked = Some(format!(
                    "{} target {} failed ({:?}): {}",
                    t.kind.as_str(),
                    t.id,
                    r.exit_code,
                    tail[tail.len().saturating_sub(6)..].join(" | ")
                ));
            } else {
                group_notes.push(format!("{} {} applied", t.kind.as_str(), t.id));
            }
        }
        for t in &tests {
            if let Some(why) = &blocked {
                skipped.push((t.id.clone(), why.clone()));
                runs.push(TargetRun {
                    target: t.id.clone(),
                    session: sb.session_record(),
                    execution: if cancelled { ExecutionState::Cancelled } else { ExecutionState::Blocked },
                    exit_code: None,
                    duration_ms: 0,
                    cases: vec![],
                    complete: false,
                    notes: vec![why.clone()],
                });
                continue;
            }
            log(&format!("  test {} ({})", t.id, t.command.join(" ")));
            let r = sb.exec_as(
                Some(crate::sandbox::TEST_USER),
                &t.command,
                &t.cwd,
                &env_bindings,
                opts.test_timeout,
                cancel,
            )?;
            let (cases, mut complete, mut notes) = import(&sb, t, &r);
            // Tests that cannot load for want of an optional module are "couldn't run", not failures of the project.
            let (cases, missing) = without_missing_modules(cases, &root);
            if let Some(why) = missing {
                notes.push(format!("{COULDNT_RUN}{why}"));
            }
            {
                let count = |o: TestOutcome| cases.iter().filter(|c| c.outcome == o).count();
                log(&format!(
                    "    → {}; {}",
                    exec_words(&r),
                    if cases.is_empty() {
                        "no per-test results".to_string()
                    } else {
                        format!(
                            "{} passed, {} failed, {} skipped",
                            count(TestOutcome::Passed),
                            count(TestOutcome::Failed) + count(TestOutcome::Errored),
                            count(TestOutcome::Skipped)
                        )
                    }
                ));
            }
            notes.extend(group_notes.iter().cloned());
            let execution = if r.cancelled {
                cancelled = true;
                ExecutionState::Cancelled
            } else if r.timed_out {
                ExecutionState::BudgetExhausted
            } else {
                ExecutionState::Completed
            };
            if execution != ExecutionState::Completed {
                complete = false;
                notes.push(format!(
                    "{} after {} ms; the sandbox was killed with all descendants",
                    execution.as_str(),
                    r.duration.as_millis()
                ));
            }
            if execution == ExecutionState::Completed && cases.is_empty() && r.exit_code != Some(0) {
                notes.push(format!("exit status {:?} with no per-test results", r.exit_code));
                let text = format!("{}\n{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
                let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
                let tail = tail[tail.len().saturating_sub(8)..].join(" | ");
                notes.push(format!("output tail: {tail}"));
                if let Some(why) = environment_failure(&r.stdout, &r.stderr, r.duration) {
                    notes.push(format!("{COULDNT_RUN}{why}"));
                }
            }
            let leaked = sb.leaked();
            if !leaked.is_empty() {
                notes.push(format!(
                    "{} process(es) left running after the target (terminated with the sandbox): {}",
                    leaked.len(),
                    leaked.join("; ")
                ));
            }
            let run = TargetRun {
                target: t.id.clone(),
                session: sb.session_record(),
                execution,
                exit_code: r.exit_code.map(i64::from),
                duration_ms: r.duration.as_millis() as u64,
                cases,
                complete,
                notes,
            };
            let d = store.publish(&[&r.stdout[..], b"\n--- stderr ---\n", &r.stderr[..]].concat(), "test_log")?;
            store.attach(&format!("trial:{trial}"), &format!("log:{}", t.id), &d)?;
            let rd = store.publish(&run.encode(), "target_run")?;
            store.attach(&format!("trial:{trial}"), &format!("run:{}", t.id), &rd)?;
            runs.push(run);
            if cancelled {
                break;
            }
        }
        log("  removing the sandbox");
        let t_remove = std::time::Instant::now();
        sb.remove();
        log(&format!("    → removed in {}", took_words(t_remove.elapsed())));
        let record = store.publish(format!("{{\"trial\":\"{trial}\"}}").as_bytes(), "trial_record")?;
        if cancelled {
            store.invalidate_trial(&trial, "cancelled")?;
        } else {
            store.finalize_trial(&trial, &record)?;
        }
    }
    let mut observation = vec![];
    if let Some(e) = env.as_ref()
        && opts.observe
    {
        // Let the relays drain, then keep the evidence with the campaign.
        std::thread::sleep(Duration::from_millis(1500));
        let obs = e.take_observations();
        let mut buf = b"[".to_vec();
        for (i, o) in obs.iter().enumerate() {
            if i > 0 {
                buf.push(b',');
            }
            buf.extend(o.encode());
        }
        buf.push(b']');
        let d = store.publish(&buf, "observations")?;
        store.attach(&format!("campaign:{campaign}"), "observations", &d)?;
        observation = summarize(&obs, e.observation_health());
    }
    if let Some(mut e) = env.take() {
        log("  removing the services the tests used and their network");
        let t_down = std::time::Instant::now();
        for p in e.teardown(true) {
            log(&format!("environment cleanup problem: {p}"));
        }
        log(&format!("    → removed in {}", took_words(t_down.elapsed())));
    }
    if cancelled {
        store.transition(&campaign, CampaignState::Interrupted)?;
    } else {
        store.transition(&campaign, CampaignState::Finalizing)?;
        store.transition(&campaign, CampaignState::Completed)?;
    }
    Ok(RunReport { campaign, graph, runs, skipped, cancelled, observation })
}

/// Plan and provision the backing services a run needs (recipes and opaque
/// services only: the project's own application processes are not started
/// for test runs). Returns the environment and the variables tests receive.
#[allow(clippy::too_many_arguments)]
fn service_env(
    home: &Home,
    root: &Path,
    files: &[std::path::PathBuf],
    graph: &ProjectGraph,
    campaign: &str,
    needed: &[String],
    observe: bool,
    log: &dyn Fn(&str),
) -> Result<(geo_env::runtime::Env, Vec<(String, String)>)> {
    let planned = geo_env::plan::plan_with_secrets(root, graph)?;
    let mut spec = planned.spec;
    let apps: Vec<Id> =
        spec.services.iter().filter(|s| s.kind == ServiceKind::Application).map(|s| s.id.clone()).collect();
    spec.services.retain(|s| s.kind != ServiceKind::Application);
    for s in &mut spec.services {
        s.depends_on.retain(|d| !apps.contains(d));
    }
    for n in needed {
        if !spec.services.iter().any(|s| s.recipe.as_ref().is_some_and(|r| r.as_str() == n)) {
            anyhow::bail!(
                "the project needs {n} but no {n} service could be planned (declare it in Compose or configuration)"
            );
        }
    }
    let mut bindings: Vec<(String, String)> =
        spec.bindings.iter().map(|b| (b.variable.clone(), b.value.clone())).collect();
    // Compose-planned services carry no bindings: supply the conventional
    // variable for each needed recipe unless one is already bound.
    for n in needed {
        let Some(r) = geo_env::recipes::get(n) else { continue };
        let Some(s) = spec.services.iter().find(|s| s.recipe.as_ref().is_some_and(|x| x.as_str() == n)) else {
            continue;
        };
        if let Some(var) = r.env_hints.first()
            && !bindings.iter().any(|(k, _)| k == var)
        {
            let alias = s.aliases.first().cloned().unwrap_or_else(|| s.id.to_string());
            bindings.push((var.clone(), geo_env::plan::expand_url(&r.url, &alias, &s.env)));
        }
    }
    let mut opts = geo_env::runtime::EnvOptions::new(&home.host_id, campaign);
    opts.pull_ledger = Some(home.pull_ledger());
    opts.verify_determinism = false;
    opts.gateways = observe;
    opts.secrets = planned.secrets;
    // Bindings may embed secret references (e.g. a declared database
    // password); they resolve only for the test processes that use them.
    let bindings = bindings
        .into_iter()
        .map(|(k, v)| geo_contracts::redact::resolve(&v, &opts.secrets.0).map(|v| (k, v)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!(e))?;
    let mut env = geo_env::runtime::Env::provision(root, files, spec, opts, log)?;
    if observe {
        env.attach_observers()?;
    }
    Ok((env, bindings))
}

/// One command's end, in words for the check log ("exit 0 in 12s").
fn exec_words(r: &crate::docker::Exec) -> String {
    let took = took_words(r.duration);
    if r.cancelled {
        format!("stopped after {took}")
    } else if r.timed_out {
        format!("timed out after {took}")
    } else {
        match r.exit_code {
            Some(c) => format!("exit {c} in {took}"),
            None => format!("ended without an exit status after {took}"),
        }
    }
}

/// A duration in words for the check log ("4s", "1m 32s").
fn took_words(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 { format!("{s}s") } else { format!("{}m {}s", s / 60, s % 60) }
}

#[cfg(test)]
mod environment_tests {
    use super::*;
    const FAST: Duration = Duration::from_secs(4);

    fn why(out: &str, err: &str, took: Duration) -> Option<String> {
        environment_failure(out.as_bytes(), err.as_bytes(), took)
    }

    #[test]
    fn missing_browser_binary_module_and_network_are_the_environment() {
        let pw = "Error: browserType.launch: Executable doesn't exist at /root/.cache/ms-playwright/chromium-1140/chrome-linux/chrome\nRun npx playwright install";
        assert!(why("", pw, FAST).unwrap().contains("browser"));
        assert!(why("", "sh: 1: playwright: not found", FAST).unwrap().contains("program"));
        assert!(why("", "Error: Cannot find module '@playwright/test'", FAST).unwrap().contains("module"));
        assert!(why("", "ModuleNotFoundError: No module named 'psycopg2'", FAST).unwrap().contains("module"));
        assert!(why("", "Error: connect ECONNREFUSED 127.0.0.1:5432", FAST).unwrap().contains("network"));
    }

    #[test]
    fn the_real_playwright_output_from_the_mastra_template_is_the_environment() {
        let out = "> client-demo-ui@1.0.0 test:e2e\n> npm run build && playwright test -c playwright.config.ts\n\nRunning 7 tests using 2 workers\nFFFFFFF\n\n  1) test/e2e/local-chat.spec.ts:13:1 › renders local history as text\n\n    Error: browserType.launch: Executable doesn't exist at /geo/home/.cache/ms-playwright/chromium_headless_shell-1243/chrome-headless-shell-linux-arm64/chrome-headless-shell\n    ║ Looks like Playwright was just installed or updated.       ║\n    ║     npx playwright install                                 ║\n";
        assert!(
            why(out, "npm error Lifecycle script `test:e2e` failed with error: | npm error code 1", FAST)
                .unwrap()
                .contains("browser")
        );
    }

    #[test]
    fn real_failures_and_slow_runs_are_not_the_environment() {
        assert!(why("", "Error: Cannot find module './helpers'", FAST).is_none());
        assert!(why("", "GET /x 404: Not Found", FAST).is_none());
        assert!(why("AssertionError: expected 3 to equal 4\nError: Cannot find module x", "", FAST).is_none());
        assert!(why("", "Expected: 1\nReceived: 2", FAST).is_none());
        assert!(why("", "1 test failed", FAST).is_none());
        assert!(why("", "Error: connect ECONNREFUSED 127.0.0.1:5432", Duration::from_secs(300)).is_none());
        assert!(why("some output", "exit 1", FAST).is_none());
    }

    fn failed(id: &str, message: &str) -> TestCase {
        TestCase { id: id.into(), outcome: TestOutcome::Errored, duration_ms: None, message: Some(message.into()) }
    }

    #[test]
    fn tests_that_cannot_load_for_a_missing_optional_module_are_taken_out_of_the_failures() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src/experiments/mypkg")).unwrap();
        std::fs::write(d.path().join("src/experiments/mypkg/__init__.py"), "").unwrap();
        let cases = vec![
            failed("t.voice", "collection failure: ModuleNotFoundError: No module named 'pyaudio'"),
            failed("t.gym", "collection failure: ModuleNotFoundError: No module named 'gymnasium.spaces'"),
            failed("t.gym2", "ModuleNotFoundError: No module named 'gymnasium'"),
            failed("t.own", "collection failure: ModuleNotFoundError: No module named 'mypkg'"),
            failed("t.api", "collection failure: ImportError: cannot import name 'x' from 'y'"),
            failed("t.real", "assert 1 == 2"),
            TestCase { id: "t.ok".into(), outcome: TestOutcome::Passed, duration_ms: None, message: None },
        ];
        let (kept, why) = without_missing_modules(cases, d.path());
        let ids: Vec<&str> = kept.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["t.own", "t.api", "t.real", "t.ok"],
            "the project's own module and API drift stay problems"
        );
        assert_eq!(
            why.as_deref(),
            Some("the modules gymnasium, pyaudio are not installed in the sandbox (3 tests could not load)")
        );
        let (kept, why) = without_missing_modules(kept, d.path());
        assert_eq!((kept.len(), why), (4, None));
    }

    #[test]
    fn the_reason_is_read_back_from_notes() {
        let n =
            ["exit status Some(1) with no per-test results".to_string(), format!("{COULDNT_RUN}a module is missing")];
        assert_eq!(couldnt_run(n.iter().map(String::as_str)), Some("a module is missing"));
        assert_eq!(couldnt_run(["x"]), None);
    }
}
