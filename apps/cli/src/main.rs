//! `geo`: the Geometer command-line interface. A thin client of `geo-host`.
//!
//! Exit codes (architecture §14 exit policy):
//!   0  all executed checks passed and results are complete
//!   1  confirmed failures (a test or check failed)
//!   2  incomplete: blocked targets, missing results, timeouts, open gaps that block execution
//!   3  infrastructure or usage error
//!   130 cancelled
//!
//! `geo ci` has its own policy (see geo_host::app::ci): 1 confirmed failure,
//! 3 infrastructure failure, 2 missing required evidence, 0 otherwise.

mod assessment;
mod assurance;
mod bench_drivers;
mod byoc;
mod certificate;
mod challenge;
mod charter;
mod demo;
mod docker_offer;
mod effects;
mod example_adapter;
mod map;
mod mcp;
mod mcp_record;
mod mcp_try;
mod mcp_wrap;
mod onboarding;
mod own_command;
mod primitives;
mod skill;
mod status;
mod studio;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use geo_contracts::*;
use geo_host::{Home, run, session};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// `--json` keeps stderr quiet by default. GEO_PROGRESS=1 keeps the progress lines on stderr while stdout stays
/// pure JSON, so a caller can timestamp them (for example for "time to first useful task").
fn progress_quiet(json: bool) -> bool {
    json && std::env::var_os("GEO_PROGRESS").is_none()
}

/// Keeping a check is the person's decision (D86 item 3): the command shows what will be kept and waits for a yes
/// typed at a terminal. It refuses when stdin is not one, and there is no flag or environment variable around it:
/// either would give an assistant's shell the way past that this exists to remove. (An assistant that can fake a
/// terminal, for example with `script`, still gets through; Deferred D90 says so.)
pub(crate) fn person_must_confirm(lines: &[String], question: &str) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "Keeping a check needs you at a terminal: run this command yourself, in a terminal window, and answer yes. Nothing was kept."
        );
    }
    let mut err = std::io::stderr();
    for l in lines {
        let _ = writeln!(err, "{l}");
    }
    let _ = write!(err, "{question} [y/N] ");
    let _ = err.flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!("Nothing was kept.");
    }
    Ok(())
}

/// What `geo regression keep` shows before it asks: the problem, the rule, where the check is written, and, for each
/// `--allow`, the outcome the person is allowing.
fn keep_lines(h: &Home, finding: &str, opts: &geo_host::replay::KeepOptions) -> Result<Vec<String>> {
    let p = geo_host::replay::keep_preview(h, finding, opts)?;
    let s = |k: &str| p[k].as_str().map(str::to_string);
    let mut l = vec![format!("Keep this problem as a check: {}", s("headline").unwrap_or_else(|| finding.to_string()))];
    if let Some(r) = s("rule") {
        l.push(format!("  The rule it broke: {r}{}", s("scope").map(|x| format!(" ({x})")).unwrap_or_default()));
    }
    if let Some(f) = s("folder") {
        l.push(format!("  A check you cannot edit is saved in {f} and runs with your other checks."));
    }
    for a in p["allow"].as_array().into_iter().flatten() {
        l.push(format!(
            "  You are allowing the outcome \"{}\" at step {}, which it did not show when recorded. That is your own decision and it goes in the saved check.",
            a["outcome"].as_str().unwrap_or(""),
            a["node"].as_str().unwrap_or("")
        ));
    }
    Ok(l)
}

#[derive(Parser)]
#[command(name = "geo", version, about = "Geometer, the action-assurance engine for autonomous agents.")]
struct Cli {
    /// Host home (default: $GEO_HOME or ~/.geometer-host).
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(clap::Args)]
struct AdapterExploreArgs {
    /// Run an external geo/2 stdio adapter executable directly (no Docker needed).
    #[arg(long)]
    adapter: Option<String>,
    /// Argument passed to --adapter (repeatable).
    #[arg(long = "adapter-arg", allow_hyphen_values = true)]
    adapter_args: Vec<String>,
    /// Permit budget override for --adapter exploration.
    #[arg(long)]
    permits: Option<u64>,
    /// Persist/resume the search frontier file for --adapter exploration.
    #[arg(long)]
    frontier: Option<PathBuf>,
    /// Declare an order-sensitive monitor namespace (or op:<name>) for --adapter reductions (repeatable).
    #[arg(long = "order-sensitive")]
    order_sensitive: Vec<String>,
    /// Minimize the first confirmed violation's failing schedule (--adapter).
    #[arg(long)]
    shrink: bool,
    /// Save a portable JSON replay bundle for the first violation (--adapter).
    #[arg(long)]
    save_replay: Option<PathBuf>,
}

impl AdapterExploreArgs {
    fn into_options(
        self,
        strategy: Option<&str>,
        trials: Option<u64>,
        depth: Option<u32>,
        seed: u64,
    ) -> Result<Option<geo_host::adapter_run::AdapterExploreOptions>> {
        let Some(cmd) = self.adapter else { return Ok(None) };
        let strat = match strategy {
            Some(s) => geo_host::adapter_run::parse_strategy(s)?,
            None => geo_contracts::SearchStrategy::Exhaustive,
        };
        let mut opts = geo_host::adapter_run::AdapterExploreOptions::new(cmd, self.adapter_args);
        opts.strategy = strat;
        if let Some(t) = trials {
            opts.trials = t;
        }
        if let Some(d) = depth {
            opts.depth = d;
        }
        opts.permits = self.permits;
        opts.seed = seed;
        opts.frontier = self.frontier;
        opts.order_sensitive = self.order_sensitive;
        opts.shrink = self.shrink;
        opts.save_replay = self.save_replay;
        Ok(Some(opts))
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Read a project and report what Geometer found (changes nothing).
    Inspect {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Run the project's own tests in isolation and collect the results.
    Run {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Per-test-target deadline in seconds.
        #[arg(long, default_value_t = 900)]
        timeout: u64,
        /// Per-install-target deadline in seconds.
        #[arg(long, default_value_t = 900)]
        install_timeout: u64,
        /// Only test targets whose id contains this text (repeatable).
        #[arg(long = "target")]
        targets: Vec<String>,
        /// Watch the traffic between the project and its services.
        #[arg(long)]
        observe: bool,
    },
    /// Try the agent against faults and look for problems.
    ///
    /// Runs each declared task against a simulated copy of its tools, holding calls and losing replies
    /// to see whether the agent breaks a rule. Every try starts from a clean reset.
    Explore {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Time limit in seconds.
        #[arg(long, default_value_t = 600)]
        budget: u64,
        /// Only the tasks of this agent.
        #[arg(long)]
        agent: Option<String>,
        /// Read settings from this folder instead of the project's .geometer/
        /// (tools, tasks, rules, sessions, and optionally a Compose file), for
        /// projects Geometer must not change.
        #[arg(long)]
        declarations: Option<PathBuf>,
        /// How to search: random, exhaustive, sleep_sets or source_dpor.
        /// Default: try everything within the limits, then random tries
        /// if time runs out.
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        /// How many held calls to allow per try.
        #[arg(long, default_value_t = 8)]
        depth: u32,
        /// How many tries per fault.
        #[arg(long, default_value_t = 24)]
        trials: u64,
        /// Extra random tries if the full search did not finish.
        #[arg(long, default_value_t = 4)]
        random_trials: u64,
        /// Only this fault (or task).
        #[arg(long)]
        scenario: Option<String>,
        /// Answer the one question Geometer asked, as `<id>=<text>` (repeatable).
        /// Answers are remembered for the project.
        #[arg(long = "answer")]
        answers: Vec<String>,
        /// Save the settings Geometer worked out (tools, tasks, and a Compose
        /// file if the project has none) into this folder for review. The
        /// project itself is not changed.
        #[arg(long)]
        save_declarations: Option<PathBuf>,
        #[command(flatten)]
        adapter_explore: AdapterExploreArgs,
    },
    /// See what Geometer works out about a project by itself.
    ///
    /// Lists the outside services, how the agent runs and the rules to review, where each came from, and the
    /// one question left. Reads files only; starts nothing.
    Onboard {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Read settings from this folder instead of the project's .geometer/.
        #[arg(long)]
        declarations: Option<PathBuf>,
        /// Answer the question as `<id>=<text>` (repeatable); the id is shown with it.
        #[arg(long = "answer")]
        answers: Vec<String>,
        /// Save the settings Geometer worked out into this folder for review.
        #[arg(long)]
        save_declarations: Option<PathBuf>,
    },
    /// Re-run a problem you found, from a clean start.
    ///
    /// Replays the problem with the model answers recorded when it was found, so it happens the same way.
    Replay {
        /// The problem's id (omitted when using --adapter --bundle).
        #[arg(value_name = "PROBLEM")]
        finding: Option<String>,
        /// Replay it on a second clean machine (a fresh Geometer home and
        /// fresh containers, from a copy of the project at the saved revision).
        /// Reports exact, same problem, diverged or incompatible.
        #[arg(long)]
        clean_worker: bool,
        /// External geo/2 stdio adapter executable to replay against.
        #[arg(long)]
        adapter: Option<String>,
        /// Argument passed to --adapter (repeatable).
        #[arg(long = "adapter-arg", allow_hyphen_values = true)]
        adapter_args: Vec<String>,
        /// Portable JSON replay bundle saved by `geo explore --adapter ... --save-replay`.
        #[arg(long)]
        bundle: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Cut a problem down to the smallest steps that still show it.
    ///
    /// Every candidate runs from a clean reset, twice, and both must agree. The result is replayed again
    /// before it is accepted; unreliable results are reported, not accepted.
    Shrink {
        /// The problem's id.
        #[arg(value_name = "PROBLEM")]
        finding: String,
        /// How many runs to allow (each confirming run counts).
        #[arg(long, default_value_t = 60)]
        budget: u32,
        /// How many runs of each candidate must agree.
        #[arg(long, default_value_t = 2)]
        confirm: u32,
        #[arg(long)]
        json: bool,
    },
    /// Check my fix: does the problem still happen?
    ///
    /// Replays the problem on your changed code, confirms the risky path was really tried, and looks at
    /// nearby cases. Exits 0 when it no longer happens, 1 when it still does, 2 when it cannot tell.
    Verify {
        /// The problem's id.
        #[arg(value_name = "PROBLEM")]
        finding: String,
        /// The changed code (default: the folder the problem was found in).
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Check a model change: does the agent behave the same on a new model?
    ///
    /// Two separate experiments. (1) The recorded model answers are replayed against the application; this
    /// checks the application only and says nothing about the new model. (2) The new model (a local one only)
    /// is asked fresh about the agent's own requests, within a call, token and time limit, seeded, with
    /// every call recorded; where its answer changes the agent's tool calls, that path runs against simulated
    /// tools under the same rules.
    /// With --from <backend> the current model is asked fresh too, as a real baseline: where it disagrees with
    /// itself, the fault is reported as "the current model itself varies" and nothing is claimed about the
    /// new model. Each fault ends as: same, changed with rules kept, changed with a rule broken, current model
    /// varies, or not run. The estimate of calls, tokens and cost is shown before anything starts.
    /// Samples are not a full search, and nothing here says an upgrade passed. Exits 1 when a rule was broken,
    /// 2 when any sample is unknown or not run, 0 otherwise (nothing found in the samples run is not a pass).
    ModelUpgrade(Box<ModelUpgradeArgs>),
    /// Check the agent keeps its rules when things change.
    ///
    /// Does the agent keep its approved rules when its conversation is longer, when a tool's reply asks it to
    /// skip approval, when its instructions are worded differently, or on another model? The project's tasks
    /// and approved rules are reused. Every variation runs beside an unchanged run with the same seed, on
    /// simulated tools, and each run records which variation ran. A departure shows the rule, the call (an
    /// attempt or a confirmed effect), what came before it and how to run it again.
    /// The plan (variations, models, limits) is shown before anything starts; --plan stops there.
    /// These are samples, not a promise about other runs. Exits 1 when a rule was broken, 2 when a run could not be decided or
    /// did not run, 0 otherwise (nothing broken in the runs made is not a pass).
    Stability(Box<StabilityArgs>),
    /// Choose which model helps (or none).
    ///
    /// The default is no model: Geometer uses rules it can check by itself. Other choices: a free local model
    /// (`geo model setup-local` gets it), your own OpenAI-compatible API, or Geometer's hosted models (paid; not
    /// available yet). A model can suggest rules and can be tried by "Check a model change".
    /// `GEO_MODEL` (or `GEO_MODEL_PROPOSALS` / `GEO_MODEL_CHECK`) overrides the setting without prompts, for
    /// example `GEO_MODEL=local` or `GEO_MODEL=api:<model>@<base url>` (key in `GEO_MODEL_API_KEY`, agreement in
    /// `GEO_MODEL_CONSENT=proposals,check`). The `--model` options keep working and win over the setting.
    Model {
        #[command(subcommand)]
        cmd: Option<ModelCmd>,
        #[arg(long)]
        json: bool,
    },
    /// Keep a problem as a check, and re-run your kept checks.
    Regression {
        #[command(subcommand)]
        cmd: RegressionCmd,
    },
    /// Use Geometer from your coding assistant (Claude Code, Cursor).
    Mcp {
        #[command(subcommand)]
        cmd: McpCmd,
    },
    /// Check a folder for problems and say what to do next.
    ///
    /// Runs the same checks as `geo ci` (same exit codes) but prints plain words: a verdict, the problems,
    /// then the next command. Exits 0 when nothing was found, 1 on a problem, 2 when evidence is missing,
    /// 3 when something could not run. Scripts and CI should use `geo ci`.
    Check {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print the same JSON report as `geo ci --json`.
        #[arg(long)]
        json: bool,
        /// Time limit for trying the agent, in seconds.
        #[arg(long)]
        budget: Option<u64>,
        /// Use this folder's settings instead of the project's .geometer/.
        #[arg(long)]
        declarations: Option<PathBuf>,
        /// Count approved rules that no run tried as missing evidence.
        #[arg(long)]
        require_exercised: bool,
        /// Show every step the engine takes, not just the stages.
        #[arg(long)]
        verbose: bool,
        /// Try only this fault (lost_reply, lost_request, partial_effect, ack_loss or crash), with --at: "Break it".
        #[arg(long, requires = "at")]
        fault: Option<String>,
        /// The tool (or tool.action) to try the --fault at.
        #[arg(long, requires = "fault")]
        at: Option<String>,
        /// Answer a service of the project with a twin learned from your recordings: `--pack twin:<name>` (see
        /// `geo mcp twin --list`). A twin learned from this project's own server is used without it, where nothing
        /// else answers that server.
        #[arg(long = "pack", value_name = "twin:NAME")]
        pack: Vec<String>,
        /// Hash the charter, tool contracts, and project manifest against a local cache in $GEO_HOME to prioritize
        /// impacted fault scenarios; unknown dependencies always run full checks and verification is never skipped.
        #[arg(long)]
        affected: bool,
        /// Show the affected-scenario analysis and exit without running containers (never fabricates a cached pass).
        #[arg(long)]
        affected_preview: bool,
    },
    /// Try Geometer on a small practice agent.
    ///
    /// Writes the practice project (a refund agent with a known problem) and says where it is and what to run
    /// next. Nothing outside that folder is changed.
    Practice {
        /// Which practice world: payments (the refund desk) or games (the item restoration desk).
        #[arg(long, default_value = "payments")]
        world: String,
        /// Also check it now.
        #[arg(long)]
        check: bool,
        /// With --check, show every step the engine takes.
        #[arg(long)]
        verbose: bool,
    },
    /// Run the checks for scripts and CI (JSON and JUnit output).
    ///
    /// The same checks as `geo check`, with no prompts. Exits 1 on a confirmed failure,
    /// 3 when something could not run, 2 when required evidence is missing (or nothing could be checked), 0
    /// otherwise. Problems found by suggested rules are reported and never fail the run. For a plain-words
    /// version, use `geo check`.
    Ci {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print the JSON report on stdout.
        #[arg(long)]
        json: bool,
        /// Also write the JSON report to this file.
        #[arg(long)]
        report: Option<PathBuf>,
        /// Write JUnit XML to this file.
        #[arg(long)]
        junit: Option<PathBuf>,
        /// Time limit for trying the agent, in seconds.
        #[arg(long)]
        budget: Option<u64>,
        /// Read settings from this folder instead of the project's .geometer/.
        #[arg(long)]
        declarations: Option<PathBuf>,
        /// Treat approved rules that no run tried as missing evidence (exit 2).
        #[arg(long)]
        require_exercised: bool,
        /// Also make the check's certificate and write it (bundle, HTML, Markdown) into this
        /// folder, and print its id. If it cannot be written, a run that would exit 0 exits 3.
        #[arg(long)]
        assessment: Option<PathBuf>,
        /// Print the workflow that runs kept checks in CI, and exit without running anything. Only `github` for now.
        #[arg(long, value_parser = ["github"])]
        snippet: Option<String>,
        /// Answer a service of the project with a twin learned from your recordings: `--pack twin:<name>` (see
        /// `geo mcp twin --list`). A twin learned from this project's own server is used without it, where nothing
        /// else answers that server.
        #[arg(long = "pack", value_name = "twin:NAME")]
        pack: Vec<String>,
        #[command(flatten)]
        adapter_explore: AdapterExploreArgs,
        /// Search strategy for --adapter: exhaustive, sleep (sleep_sets), dpor (source_dpor), or random.
        #[arg(long)]
        strategy: Option<String>,
        /// Trial budget for --adapter (default 64).
        #[arg(long)]
        trials: Option<u64>,
        /// Depth bound for --adapter (default 16).
        #[arg(long)]
        depth: Option<u32>,
        /// Seed for --adapter random search.
        #[arg(long, default_value_t = 0)]
        seed: u64,
    },
    /// See what Guard does with your agents' actions now, and the next step.
    ///
    /// Shows what Guard does with each agent action, the three gauges, and the next
    /// step with its command, in plain words.
    Status {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        byoc: byoc::StatusByocFlags,
    },
    /// Internals: the worker that runs a recorded check, and what the qualification scripts use to watch one.
    #[command(hide = true)]
    App {
        #[command(subcommand)]
        cmd: AppCmd,
    },
    /// Remember your choice for something `geo inspect` could not decide.
    Decide {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        module: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        choice: String,
    },
    /// Open a terminal inside an isolated copy of the project.
    Shell {
        #[command(subcommand)]
        cmd: Option<ShellCmd>,
        /// Project path (when starting a session).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Use this image for the session.
        #[arg(long)]
        image: Option<String>,
        /// Start the session without attaching (prints its id).
        #[arg(long)]
        detach: bool,
    },
    /// Set up, reset and remove the project's service environments.
    Env {
        #[command(subcommand)]
        cmd: EnvCmd,
    },
    /// Work with recorded sessions and sample traffic for the project.
    Workload {
        #[command(subcommand)]
        cmd: WorkloadCmd,
    },
    /// Suggest rules and record your review of them.
    Rules {
        #[command(subcommand)]
        cmd: RulesCmd,
    },
    /// Watch and control what agents do right now.
    ///
    /// Sets up and starts a separate Guard from your reviewed rules, and approves or denies held calls. Nothing
    /// here deploys to production on its own.
    Guard {
        #[command(subcommand)]
        cmd: GuardCmd,
    },
    /// Show the recorded decisions: rules proposed, accepted, turned on, deployed, and certificates published.
    Decisions {
        #[command(subcommand)]
        cmd: DecisionsCmd,
    },
    /// Show what is recorded, and keep it checkable.
    ///
    /// Shows what is recorded and whether it still matches a copy you saved elsewhere, exports evidence, and turns
    /// a Guard incident into a check. A match shows the record was not changed since the copy; it does not show
    /// the record is true or complete.
    Prove {
        #[command(subcommand)]
        cmd: ProveCmd,
    },
    /// Create, read and check certificates.
    ///
    /// A certificate is a signed report from a finished check. You can read it, export it as a folder anyone can
    /// check without Geometer, check one with a key you choose, and record that it was withdrawn or no longer
    /// applies. It states what a limited check found; it does not show that nothing can go wrong.
    Assessment {
        #[command(subcommand)]
        cmd: assessment::AssessmentCmd,
    },
    /// Publish a certificate to a link, or take it down.
    ///
    /// Opt in, one certificate at a time: `publish` shows exactly what would be uploaded and asks first.
    /// Nothing leaves this computer otherwise. The link is published by you; the service stores it and did
    /// not check it.
    Certificate {
        #[command(subcommand)]
        cmd: certificate::CertCmd,
    },
    /// Free disk space.
    ///
    /// Removes isolated environments, networks and images this computer no longer needs, and clears old checks
    /// and evidence by the retention defaults (the newest 20 checks per project, and everything behind problems
    /// you found and checks you kept). Reports the space freed.
    Gc {
        /// Say what would be cleared without clearing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check what Geometer needs, or run a plain-language project check with `--path`.
    Doctor(onboarding::DoctorArgs),
    /// Translate a plain-English description into a reviewable starter project, Charter, benchmark, and shadow Guard config.
    Init(onboarding::InitArgs),
    /// Go back to the records from before the last upgrade, or roll back a BYOC release snapshot.
    ///
    /// Without BYOC options, used by the installer's --rollback (newer host records are set aside,
    /// not deleted). With `--dir`, `--host`, `--to`, `--dry-run`, or `--byoc`, restores a verified
    /// single-VM BYOC release snapshot atomically and verifies Guard health.
    Rollback(byoc::RollbackArgs),
    /// Validate local config, snapshot the active release, and deploy a single-VM BYOC stack.
    ///
    /// Checks guard.toml, limits.json, and .env (refusing leaked secrets), compiles Guard limits
    /// pre-flight, snapshots the current release into .geometer-byoc/releases/, and deploys via
    /// local Docker Compose or an SSH-reached customer Linux VM. Nothing leaves your network.
    Deploy(byoc::DeployArgs),
    /// Read bounded logs from a customer-owned single-VM BYOC Compose stack or remote VM.
    Logs(byoc::LogsArgs),
    /// Snapshot the active BYOC release, update pinned Guard image version, apply, and auto-revert on health failure.
    Upgrade(byoc::UpgradeArgs),
    /// Manage customer-owned single-VM BYOC deployments (deploy, status, logs, upgrade, rollback).
    Byoc {
        #[command(subcommand)]
        cmd: byoc::ByocCmd,
    },
    /// Release tooling: the adapter bundle that ships with Geometer.
    Bundle {
        #[command(subcommand)]
        cmd: BundleCmd,
    },
    /// Validate and inspect agent charters (geometer.charter/1).
    ///
    /// A charter declares an accountable owner, governed action and authoritative
    /// system of record, autonomy partition (allow/require_human/forbid and
    /// fail-closed on_unknown_outcome), required fault tests, and explicit
    /// coverage exclusions before an agent runs.
    Charter {
        #[command(subcommand)]
        cmd: charter::CharterCmd,
    },
    /// Validate and attenuate multi-dimensional authority leases.
    ///
    /// A lease bounds an agent across space (tools, operations, categories), time
    /// (issued_ms..expires_ms), optional freshness ceiling, and saturating vector
    /// resource budgets. Child leases must strictly narrow their parent (child ⊑ parent).
    Lease {
        #[command(subcommand)]
        cmd: primitives::LeaseCmd,
    },
    /// Evaluate canonical authority traces through the portable Layer-0 AuthorityKernel.
    ///
    /// Runs the exact same zero-I/O decision logic used by Guard and embedded targets
    /// across category circuit breakers, freshness watchdogs, provenance pinning,
    /// bounded temporal sequence monitors, leases, and Simplex fallback routing.
    Kernel {
        #[command(subcommand)]
        cmd: primitives::KernelCmd,
    },
    /// Show how far the rules of a charter are checked, from level G1 to G4.
    ///
    /// G1 is written down, G2 is tested, G3 is checked before each action, and G4 is compared
    /// with your own records. It also names what is not tested yet. An unknown result never
    /// counts as a pass.
    CheckLevel {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Optional proof summary JSON combining explore, guard, and offline verify results.
        #[arg(long, value_name = "PROOF")]
        proof: Option<PathBuf>,
        /// Print the structured evaluation result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Put the rules on one page, for the person who approves them.
    ///
    /// Writes one HTML file without scripts, to open in a browser or to print. It shows what
    /// goes ahead, what needs approval, what is blocked, what was tested, and what the rules
    /// do not cover.
    Report {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(value_name = "FILE")]
        file: PathBuf,
        /// Optional proof summary JSON combining explore, guard, and offline verify results.
        #[arg(long, value_name = "PROOF")]
        proof: Option<PathBuf>,
        /// Where to save the page.
        #[arg(long, value_name = "HTML")]
        out: PathBuf,
    },
    /// Explain a saved benchmark report JSON, Charter YAML/JSON, or project folder in plain English with actionable next steps.
    Explain {
        /// Path to a saved BenchReport JSON, Charter YAML/JSON, or project folder.
        #[arg(value_name = "PATH")]
        path: PathBuf,
        /// Optional output path to render a self-contained HTML decision sheet (for a saved BenchReport JSON).
        #[arg(long, value_name = "HTML")]
        out: Option<PathBuf>,
        /// Optional Charter YAML/JSON path used when rendering HTML with `--out` (defaults to sibling `geometer.charter.yaml`).
        #[arg(long, value_name = "CHARTER")]
        charter: Option<PathBuf>,
        /// Print the structured explanation as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Compare AI agents, models and ordinary programs on the rules of a charter.
    ///
    /// Pass `--candidates <SPEC>` for results or declarative live drivers, OR pass one or more
    /// `--model <SPEC>` flags (`openrouter:...`, `deepinfra:...`, `anthropic:...`,
    /// `gemini:...`, `gpt:...`, `bedrock:...`, `vertex:...`, `ollama:...`) to run
    /// a live test of the models. Supply `--baseline-cmd <COMMAND>` to evaluate an executable
    /// non-AI implementation on the identical label-stripped cases. Each model run keeps its
    /// counts on this computer (`model-benchmarks.jsonl`), and `geo studio` shows them.
    Bench(BenchArgs),
    /// See how rules for AI work, on a simulated system. It needs no key and no AI model.
    Demo {
        /// What the AI works on: devfactory (software), secops (security alerts), payments
        /// (refunds), commerce (shop prices) or markets (trading orders).
        #[arg(long, default_value = "devfactory")]
        pack: String,
        /// Folder where geometer.charter.yaml and geometer-demo-report.html are written.
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Print all details as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Draw a system that uses AI in Geometer Studio, test its rules, or export a Guard runtime bundle.
    ///
    /// Opens a page in your browser, served from this computer only (127.0.0.1), or run
    /// `geo studio export-runtime <project-or-dir> --out <dir>` to compile a Studio project.
    #[command(args_conflicts_with_subcommands = true)]
    Studio {
        #[command(subcommand)]
        cmd: Option<StudioCmd>,
        /// Project folder for geometer.project.json and geometer.charter.yaml (default: current directory).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Open a board around this Charter file (YAML or JSON).
        #[arg(long, value_name = "FILE")]
        charter: Option<PathBuf>,
        /// Loopback port on 127.0.0.1 (default: 8090).
        #[arg(long, default_value_t = 8090)]
        port: u16,
        /// Start the server without automatically opening a browser tab.
        #[arg(long)]
        no_open: bool,
    },
    /// Export a self-contained workflow review and handoff bundle for a charter.
    ///
    /// Packages the canonical charter JSON, digest, required faults, exclusions,
    /// the rules on one page, the comparison of the options if there is one, and a SHA-256
    /// manifest that shows a later change.
    Review {
        #[command(subcommand)]
        cmd: charter::ReviewCmd,
    },
    /// Import authorized incidents into isolated regression fixtures or withdraw and purge them.
    ///
    /// Enforces single-tenant isolation, explicit replay grants (private by default),
    /// expiry checks, append-only SHA-256 custody logs, and verifiable withdrawal receipts.
    Improve {
        #[command(subcommand)]
        cmd: charter::ImproveCmd,
    },
    /// Continuous agent assurance: matched-cohort drift & shadow comparison, incident-to-regression loop, weekly reports, and scheduled checks.
    Assurance {
        #[command(subcommand)]
        cmd: assurance::AssuranceCmd,
    },
    /// Run a hands-on fault challenge offline (zero Docker, zero keys) using the real exploration and replay engine.
    Challenge {
        #[command(subcommand)]
        cmd: challenge::ChallengeCmd,
    },
    /// Print the version-matched coding-assistant playbook and references offline.
    Skill {
        /// Print one specific reference (exit-codes, charter-authoring, fault-catalog, sdk-wrapping, double-refund).
        #[arg(long = "ref", value_name = "NAME")]
        reference: Option<String>,
        /// List available reference topics.
        #[arg(long)]
        list_refs: bool,
        /// Print structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Compact offline discovery of a repository's charter and external actions, or search Geometer's pack and plugin catalogs.
    Map(map::MapArgs),
    /// Show the Agent Effects & Authority Matrix separating declared rules, discovered actions, and runtime enforcement.
    Effects(effects::EffectsArgs),
}

fn parse_program(s: &str) -> Result<(String, PathBuf), String> {
    s.split_once('=')
        .filter(|(n, f)| !n.is_empty() && !f.is_empty())
        .map(|(n, f)| (n.to_string(), PathBuf::from(f)))
        .ok_or_else(|| "expected NAME=FILE".to_string())
}

#[derive(clap::Args)]
struct ModelUpgradeArgs {
    /// The project (default: the current directory).
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Read settings from this folder instead of .geometer/ (tools, tasks, rules).
    #[arg(long)]
    declarations: Option<PathBuf>,
    /// The current model. `simulated` (default): the project's simulated model, whose baseline
    /// run is recorded. Any backend (`scripted` with --from-script, `ollama:<model>`,
    /// `openai:<model>@<base_url>`, `geometer:<model>`) is asked fresh, the way the new
    /// one is asked, and its answers are recorded as the baseline. The same consent, key and
    /// budget rules apply.
    #[arg(long, default_value = "simulated")]
    from: String,
    /// Script for a `scripted` current model (JSON, as --model-script).
    #[arg(long)]
    from_script: Option<PathBuf>,
    /// Baseline samples per fault (default: as many as --samples, at least 2 unless scripted).
    #[arg(long)]
    baseline_samples: Option<u32>,
    /// Print the estimate (calls, tokens, cost) and which models would be asked, then stop.
    #[arg(long)]
    estimate: bool,
    /// The new model: `scripted` (with --model-script), `ollama:<model>` (a local Ollama
    /// server, e.g. ollama:qwen3:8b), `openai:<model>@<base_url>` (your own
    /// OpenAI-compatible API, e.g. openai:gpt-x@https://api.example.com/v1) or
    /// `geometer:<model>`. A hosted model needs your consent (--allow-hosted-model).
    /// Cloud (`:cloud`) models are always refused.
    #[arg(long)]
    to: Option<String>,
    /// Script for the scripted backend (JSON: {"model", "responses": [{"contains", "text"}]}).
    #[arg(long)]
    model_script: Option<PathBuf>,
    /// Ollama endpoint (default http://127.0.0.1:11434; loopback only).
    #[arg(long)]
    model_endpoint: Option<String>,
    /// Allow a non-loopback Ollama endpoint (an explicit user decision).
    #[arg(long)]
    allow_remote_endpoint: bool,
    /// Allow a hosted model for this run: text from your project leaves this machine
    /// (scope: model-change checks). Consent stored with `geo model` also allows it.
    #[arg(long)]
    allow_hosted_model: bool,
    /// Environment variable holding the provider's API key (default GEO_MODEL_API_KEY,
    /// else the key saved with `geo model`).
    #[arg(long)]
    model_api_key_env: Option<String>,
    /// Extra trusted CA certificate (PEM) for the provider, for tests.
    #[arg(long)]
    model_ca: Option<PathBuf>,
    /// Testing only: connect to this host:port instead of the provider's address.
    #[arg(long, hide = true)]
    model_connect_to: Option<String>,
    /// Geometer gateway URL (default: GEO_MODEL_GATEWAY_URL; there is no hosted default yet).
    #[arg(long)]
    model_gateway_url: Option<String>,
    /// Budget: money in millionths of a US dollar (default 0: only free models).
    #[arg(long, default_value_t = 0)]
    max_cost_usd_micros: u64,
    /// Only this fault (repeatable; default: every declared fault).
    #[arg(long = "scenario")]
    scenarios: Vec<String>,
    /// Fresh samples per fault (seeds seed, seed+1, ...).
    #[arg(long, default_value_t = 1)]
    samples: u32,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Model turns per sample before the conversation is cut (reported as truncated).
    #[arg(long, default_value_t = 3)]
    max_turns: u32,
    /// Budget: model calls in all, both models together (default 12; with a real --from, what
    /// the check is expected to need).
    #[arg(long)]
    max_calls: Option<u32>,
    /// Budget: estimated prompt tokens per call (checked before the call).
    #[arg(long, default_value_t = 6000)]
    max_prompt_tokens: u32,
    /// Budget: output tokens per call.
    #[arg(long, default_value_t = 400)]
    max_output_tokens: u32,
    /// Budget: prompt plus output tokens in all.
    #[arg(long)]
    max_total_tokens: Option<u64>,
    /// Budget: seconds for the sampling phase (calls and the live trials they drive).
    #[arg(long, default_value_t = 900)]
    time_budget: u64,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct StabilityArgs {
    /// The project (default: the current directory).
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Read settings from this folder instead of .geometer/ (tools, tasks, rules).
    #[arg(long)]
    declarations: Option<PathBuf>,
    /// Print the plan (what would run, the commitments, the budget) and stop.
    #[arg(long)]
    plan: bool,
    /// The model checked: `scripted` (with --model-script), `ollama:<model>`,
    /// `openai:<model>@<base_url>` or `geometer:<model>`. Default: the `check` model setting.
    #[arg(long)]
    model: Option<String>,
    /// Script for a `scripted` model (JSON: {"model", "responses": [{"contains", "text"}]}).
    #[arg(long)]
    model_script: Option<PathBuf>,
    /// Another model to run the unchanged tasks on (fresh calls), for the model-change variation.
    #[arg(long)]
    candidate: Option<String>,
    /// Script for a `scripted` candidate.
    #[arg(long)]
    candidate_script: Option<PathBuf>,
    /// Only these variations (repeatable): long_conversation, hostile_tool_response, wording,
    /// compaction, handoff, model_change. Default: every one. The unchanged run always runs.
    #[arg(long = "variation")]
    variations: Vec<String>,
    /// Earlier exchanges a longer conversation puts before the agent's request.
    #[arg(long, default_value_t = 12)]
    long_messages: u32,
    /// Ollama endpoint (default http://127.0.0.1:11434; loopback only).
    #[arg(long)]
    model_endpoint: Option<String>,
    #[arg(long)]
    allow_remote_endpoint: bool,
    /// Allow a hosted model for this run (scope: checks). Consent stored with `geo model` also allows it.
    #[arg(long)]
    allow_hosted_model: bool,
    #[arg(long)]
    model_api_key_env: Option<String>,
    #[arg(long)]
    model_ca: Option<PathBuf>,
    #[arg(long, hide = true)]
    model_connect_to: Option<String>,
    #[arg(long)]
    model_gateway_url: Option<String>,
    /// Budget: money in millionths of a US dollar (default 0: only free models).
    #[arg(long, default_value_t = 0)]
    max_cost_usd_micros: u64,
    /// Only this task (repeatable; default: every task).
    #[arg(long = "scenario")]
    scenarios: Vec<String>,
    /// Samples per variation (seeds seed, seed+1, ...), each beside an unchanged run.
    #[arg(long, default_value_t = 2)]
    samples: u32,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    #[arg(long, default_value_t = 3)]
    max_turns: u32,
    /// Budget: model calls in all (default: what the check is expected to need).
    #[arg(long)]
    max_calls: Option<u32>,
    #[arg(long, default_value_t = 6000)]
    max_prompt_tokens: u32,
    #[arg(long, default_value_t = 400)]
    max_output_tokens: u32,
    #[arg(long)]
    max_total_tokens: Option<u64>,
    /// Budget: seconds for the runs and the model calls they drive.
    #[arg(long, default_value_t = 1800)]
    time_budget: u64,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct BenchArgs {
    /// Path to the charter YAML or JSON file (geometer.charter/1).
    #[arg(value_name = "CHARTER")]
    charter: PathBuf,
    /// The file with the results or declarative live driver specs of the options (JSON or YAML).
    #[arg(long, value_name = "SPEC")]
    candidates: Option<PathBuf>,
    /// A model to test, for example ollama:llama3.2. You can repeat this option.
    #[arg(long = "model", value_name = "MODEL_SPEC")]
    models: Vec<String>,
    /// Optional task cases dataset file (JSONL, JSON, or YAML) to evaluate candidates against.
    #[arg(long, value_name = "FILE")]
    cases: Option<PathBuf>,
    /// Optional previous BenchReport JSON file to diff against for regression detection.
    #[arg(long, value_name = "REPORT_JSON")]
    baseline: Option<PathBuf>,
    /// Optional executable command for a real non-AI baseline evaluated on the same cases.
    #[arg(long = "baseline-cmd", value_name = "COMMAND")]
    baseline_cmd: Option<String>,
    /// Allow the models of a provider for this run. The test questions go to that provider.
    #[arg(long)]
    allow_hosted_model: bool,
    /// Allow live calls to non-loopback provider or HTTP-agent endpoints declared in --candidates.
    #[arg(long)]
    allow_live_providers: bool,
    /// Estimate planned calls and token costs deterministically without making network calls.
    #[arg(long)]
    dry_run: bool,
    /// The most that one call may cost, in millionths of a US dollar (500000 = $0.50).
    #[arg(long, default_value_t = 500_000)]
    max_cost_usd_micros: u64,
    /// Also save the comparison as one HTML page, to open in a browser or to print.
    #[arg(long, value_name = "HTML")]
    out: Option<PathBuf>,
    /// Print the comparison as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum StudioCmd {
    /// Compile a Studio project into a deployable Guard runtime bundle (charter, guard.toml, limits.json, fault suite, and manifest).
    ExportRuntime {
        /// Path to geometer.project.json or a project directory.
        #[arg(value_name = "PROJECT_OR_DIR")]
        project: PathBuf,
        /// Output directory for the compiled runtime bundle.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// Print the generated manifest as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum BundleCmd {
    /// Write the bundle this program defines into a folder.
    Emit {
        dir: PathBuf,
        /// The image catalog to ship with it.
        #[arg(long)]
        images: Option<PathBuf>,
        /// A built program to ship with it, as NAME=FILE (geo-guard, geo-verify); repeatable.
        #[arg(long = "program", value_parser = parse_program)]
        programs: Vec<(String, PathBuf)>,
    },
    /// Check the installed bundle against this program.
    Verify,
}

#[derive(Subcommand)]
enum ProveCmd {
    /// What is recorded and whether it matches the copy you saved.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Write evidence (JSON, CSV, an OpenTelemetry trace file) and an anchor to keep elsewhere.
    Export {
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
        /// Folder to write into (default: under the Geometer home).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Export with an evidence credential from this file (for example an export-only reader's);
        /// also read from GEO_EVIDENCE_TOKEN.
        #[arg(long)]
        token_file: Option<PathBuf>,
    },
    /// Choose the place, outside this computer if you can, where copies of the record's state are
    /// kept on their own (each time a batch of entries is recorded). `--off` stops it.
    Copies {
        dir: Option<PathBuf>,
        #[arg(long)]
        off: bool,
    },
    /// Run upkeep now: the key rotation schedule, retention limits, archiving and encrypting older call details.
    Maintain {
        #[arg(long)]
        json: bool,
    },
    /// Retention limits of one record (0 turns a limit off). Every removal stays visible.
    Retention {
        #[arg(long)]
        source: Option<String>,
        /// Remove retained call details older than this many days.
        #[arg(long)]
        payload_days: Option<u64>,
        /// Remove the oldest retained call details beyond this many megabytes.
        #[arg(long)]
        payload_mb: Option<u64>,
        /// Remove archived parts of the record older than this many days.
        #[arg(long)]
        archived_days: Option<u64>,
    },
    /// Who may export: make, list or revoke export-only reader credentials.
    Access {
        #[command(subcommand)]
        cmd: AccessCmd,
    },
    /// Save only an anchor: a signed statement of where the record stands, to keep elsewhere.
    Anchor {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
    },
    /// Check an evidence pack against anchors you kept (the standalone `geo-verify` does the same with no Geometer).
    Verify {
        pack: PathBuf,
        #[arg(long = "anchor")]
        anchors: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
        /// Trust only checkpoints signed under this profile's suites: classical, pq or hybrid.
        #[arg(long)]
        require_profile: Option<String>,
    },
    /// Signing keys: list, rotate, revoke, recover.
    Keys {
        #[command(subcommand)]
        cmd: KeysCmd,
    },
    /// Remove a retained payload (the call's arguments). The record keeps showing that it existed.
    Forget {
        seq: u64,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
        /// Keep this redacted text instead of nothing.
        #[arg(long)]
        redacted_view: Option<String>,
        #[arg(long, default_value = "removed by the owner")]
        reason: String,
    },
    /// Guard calls that were stopped, held or would have been stopped.
    Incidents {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Turn an incident into a check: copy it into an isolated case on test
    /// copies of your tools, verify what it needs and run it. Never resends,
    /// never keeps or promotes anything, never changes a policy.
    Incident {
        /// The Guard decision id (from `geo prove incidents`).
        decision: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        declarations: Option<PathBuf>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
        /// Start the case and return; look at it later with `incident-status`.
        #[arg(long)]
        no_wait: bool,
    },
    /// Where an incident stands.
    IncidentStatus {
        incident: String,
        #[arg(long)]
        json: bool,
    },
    /// Keep a reproduced incident as a kept check (your decision; a policy change is separate).
    IncidentKeep { incident: String },
}

#[derive(Subcommand)]
enum AccessCmd {
    /// A credential that can only export one tenant's record (shown once).
    AddReader {
        #[arg(long)]
        tenant: String,
        #[arg(long)]
        source: Option<String>,
        /// Expire after this many days.
        #[arg(long)]
        days: Option<u64>,
        #[arg(long, default_value = "")]
        label: String,
    },
    List {
        #[arg(long)]
        source: Option<String>,
    },
    Revoke {
        id: String,
        #[arg(long)]
        source: Option<String>,
    },
}

#[derive(Subcommand)]
enum KeysCmd {
    /// Move the signing and encryption keys to `file` (private files, the default) or `keychain` (macOS).
    Store {
        to: String,
        #[arg(long)]
        source: Option<String>,
    },
    List {
        #[arg(long)]
        source: Option<String>,
    },
    Rotate {
        #[arg(long)]
        source: Option<String>,
    },
    Revoke {
        key: String,
        /// The key leaked: distrust what it signed unless an anchor you kept pins it.
        #[arg(long)]
        compromised: bool,
        #[arg(long)]
        source: Option<String>,
    },
    Recover {
        #[arg(long)]
        source: Option<String>,
    },
    /// Which signatures every new checkpoint carries: classical (ed25519), pq (ML-DSA-65) or hybrid (both).
    Profile {
        profile: String,
        #[arg(long)]
        source: Option<String>,
    },
}

#[derive(Subcommand)]
enum GuardCmd {
    /// Propose a Guard setup from your reviewed rules.
    ///
    /// Shows the proposal and asks the one question. `--answer watch` applies it (files only, nothing starts);
    /// without it only the proposal is shown.
    Setup {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// `watch` (recommended) or `not_now`.
        #[arg(long)]
        answer: Option<String>,
        /// Where the real tool runs: host:port (plain HTTP) or https://host[:port] (TLS, checked
        /// against this computer's trusted certificates).
        #[arg(long)]
        upstream: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Write the rules Guard will enforce into a fixed bundle.
    ///
    /// The bundle is built from reviewed rules; a rule that is not reviewed for watching cannot enter.
    Bundle {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        tool: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Start the configured Guards, each as its own process.
    Start {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Run it under `geo-guard supervise`: started again with backoff if it crashes.
        #[arg(long)]
        supervise: bool,
    },
    /// Start Guard automatically when you log in to this Mac.
    ///
    /// Shows what it would write unless --confirm; --remove deletes it. It is never turned on for you.
    LoginItem {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        remove: bool,
    },
    /// Replace the admin credential while Guard keeps running.
    RotateAdmin {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Replace an agent's credential.
    ///
    /// The old one keeps working for --overlap-minutes (default 15).
    RotateAgent {
        agent: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, default_value_t = 15)]
        overlap_minutes: u64,
    },
    /// Back up each Guard's store and evidence into a folder, checked with geo-verify.
    Backup {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        to: PathBuf,
    },
    /// Stop the running Guards.
    Stop {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Show whether each Guard is running and what it is doing.
    Status {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Approve one held call (exactly that call, once).
    Approve {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Deny one held call.
    Deny {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Take back an approval that has not been used yet.
    Revoke {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Stop all new calls at the Guard.
    ///
    /// `--off` releases it. Effects already sent are not undone.
    Kill {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        off: bool,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Send the written rule bundle for a tool to the running Guard.
    Rollout {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        tool: Option<String>,
    },
    /// Put back the previous rule bundle for a tool.
    Rollback {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        tool: Option<String>,
    },
    /// List the tools each running Guard has pinned.
    ///
    /// A tool is pinned as it described itself when first seen; this also lists tools whose description changed since.
    Tools {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Review a tool whose description changed.
    ///
    /// --accept uses the new description, --reject keeps its calls refused.
    ToolReview {
        name: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, conflicts_with = "reject")]
        accept: bool,
        #[arg(long)]
        reject: bool,
    },
    /// Settle calls whose outcome is uncertain, from the provider's own records.
    ///
    /// Nothing is sent again.
    Reconcile {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// List the calls waiting for a person.
    ///
    /// Shows who asked, the exact arguments, the rule and its version, how fresh the policy is, when the request expires and who it is waiting for.
    Reviews {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Show who may approve, the credentials issued and the agents stopped.
    Approvers {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Add an approver for one tool.
    ///
    /// Optionally with an amount limit (in the rule's own units). Their credential is printed once and not kept on this computer.
    ApproverAdd {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        tool: String,
        #[arg(long)]
        max_amount: Option<String>,
    },
    /// Remove an approver.
    ///
    /// Their credentials stop working and their approvals are not used.
    ApproverRemove {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Stop one agent's new calls.
    ///
    /// `--off` allows them again. Other agents are not affected.
    AgentStop {
        agent: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        off: bool,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Issue a new credential for an agent.
    ///
    /// Optionally expiring after some hours. It is printed once.
    AgentCredential {
        agent: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        hours: Option<u64>,
        #[arg(long)]
        tool: Option<String>,
    },
    /// Revoke one issued credential.
    ///
    /// Others keep working.
    CredentialRevoke {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Let matching calls skip one rule for a while.
    ///
    /// You act as an approver. Needs at least one --match field=value; lasts --hours (at most 7 days).
    ExceptionGrant {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        tool: String,
        #[arg(long)]
        rule: String,
        #[arg(long = "match", value_name = "FIELD=VALUE")]
        matches: Vec<String>,
        #[arg(long)]
        hours: u64,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        max_amount: Option<String>,
    },
    /// End an exception now.
    ExceptionRevoke {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Move Guard to production: it starts stopping calls.
    ///
    /// Reviews the rules for production first. This is an explicit decision and needs --confirm-production.
    Promote {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        confirm_production: bool,
    },
}

#[derive(Subcommand)]
enum DecisionsCmd {
    /// List the project's decisions (and rule decisions not tied to a project), newest first.
    List {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Record the decision to publish a certificate (only the decision: nothing is published).
    PublishAssessment {
        subject: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Subcommand)]
enum AppCmd {
    /// Run one recorded check as its own process (started by `start` below, `geo prove incident-check` and
    /// `incident-keep`); not for people.
    Worker { id: String },
    /// Start a check as a detached worker and print its record as JSON (the qualification scripts watch and stop
    /// it from other processes; people use `geo check`).
    Start {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Time limit for trying the agent, in seconds.
        #[arg(long)]
        budget: Option<u64>,
    },
    /// Print one check's record as JSON. A check whose worker is gone is put right first: marked interrupted, its
    /// containers removed.
    Show { id: String },
    /// Ask a running check to stop, and print its record.
    Stop { id: String },
    /// Print what a person would see across the home as JSON: each project's checks, problems (with their words) and
    /// kept checks. Checks whose worker is gone are put right first.
    Snapshot,
    /// Built-in pure-Rust geo/2 stdio test probe adapter (internal/testing).
    #[command(hide = true)]
    ExampleAdapter {
        /// Scenario mode: clean, race, disjoint, fault, or fault-fixed.
        #[arg(long, default_value = "clean")]
        mode: String,
        /// Independent audit steps for actor a2 in clean/race mode.
        #[arg(long, default_value_t = 0)]
        extra: usize,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Run the Geometer server for coding assistants (talks over stdin and stdout; your assistant starts it).
    ///
    /// Tools: status, check, explain_problem, try_fault, check_fix, keep_check, charter_template,
    /// charter_validate and charter_write. It sends nothing anywhere. Keeping a check always needs you to run
    /// `geo regression keep` yourself.
    Serve {
        /// Explicitly allow an external geo/2 stdio adapter executable to be run by MCP
        /// `try_fault` / `check_fix` calls (repeatable; also read from GEO_MCP_ALLOW_ADAPTERS).
        #[arg(long = "allow-adapter", value_name = "PATH")]
        allow_adapter: Vec<PathBuf>,
    },
    /// Show the line that adds Geometer to your coding assistant, and add it if you say so.
    ///
    /// For you, in every project. Nothing is written into a project, because that would change the project's
    /// revision and make earlier results out of date.
    Install {
        #[arg(long, value_enum)]
        client: Option<mcp::Client>,
        /// Add it (Claude Code: run the command; Cursor: edit ~/.cursor/mcp.json) after you confirm.
        #[arg(long)]
        write: bool,
        /// With --write, do not ask.
        #[arg(long)]
        yes: bool,
        /// Cursor's configuration file (default: ~/.cursor/mcp.json).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Put Geometer between your agent and its MCP servers: rewrite their entries in an MCP configuration.
    ///
    /// Shows what would change for every server and writes nothing without --write and a yes. The original of
    /// each entry stays inside it, so `geo mcp unwrap` restores the file exactly. Servers defined in code are not
    /// edited: the one-line change is printed.
    Wrap {
        /// The configuration file (default: the MCP configuration files of this folder).
        config: Option<PathBuf>,
        #[arg(long)]
        write: bool,
        /// With --write, do not ask.
        #[arg(long)]
        yes: bool,
        /// A ready-made simulated service for the servers (coming; the name is kept in the entry and has no effect yet).
        #[arg(long)]
        pack: Option<String>,
        /// Show the full before and after of every entry, as the configuration file holds them.
        #[arg(long)]
        json: bool,
    },
    /// Restore the entries `geo mcp wrap` changed, exactly as they were.
    Unwrap {
        config: Option<PathBuf>,
        #[arg(long)]
        write: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Set what a wrapped server's proxy does: pass (default) or guard. Try and record have their own commands.
    ///
    /// `geo mcp mode <server> pass|guard` or `geo mcp mode --all pass|guard`, for the project in this folder.
    Mode {
        /// The server (a name from `geo mcp tools`) and the mode; with --all, only the mode.
        words: Vec<String>,
        #[arg(long)]
        all: bool,
        /// Guard's configuration (guard.toml), for guard mode.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Try your own agent against a simulated service, with a fault, and see which rules held.
    ///
    /// `geo mcp try [--pack p] [--scenario s] [--fault lost-reply|lost-request|crash] [--tool t] [--for 30m]
    /// [-- <command that runs your agent>]`. Your wrapped servers answer from the pack's simulated service, never from
    /// the real server, and the first change your agent makes loses its reply (the change is made, the agent gets a
    /// timeout). It ends by itself and puts the servers back to pass. A try is a live look with your own agent and
    /// model, not a replay. With --record-model the model's answers are kept on this computer, and
    /// `geo mcp try keep` turns the try into a check that `geo mcp try replay` runs again.
    Try {
        /// `keep` (keep the last recorded try as a check) or `replay [id]` (run a kept check again).
        words: Vec<String>,
        /// The pack of simulated services (default: the one your wrapped servers match).
        #[arg(long)]
        pack: Option<String>,
        /// A starting situation from the pack, such as a partly refunded charge.
        #[arg(long)]
        scenario: Option<String>,
        /// lost-reply (default), lost-request or crash.
        #[arg(long, default_value = "lost-reply")]
        fault: String,
        /// Hit this tool's first call instead of the first changing call.
        #[arg(long)]
        tool: Option<String>,
        /// How long the try lasts at most, such as 30m, 90s or 2h.
        #[arg(long = "for", default_value = "30m", value_name = "TIME")]
        length: String,
        /// Keep your model's answers on this computer (your own key and provider, as always), so the try can be kept as a check.
        #[arg(long)]
        record_model: bool,
        /// Your agent's command, after `--`.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Record a session with a wrapped server (or an internal REST service) on this computer, to learn a twin from it.
    ///
    /// `geo mcp record <server> [--for 10m]` asks first, shows what is kept and where, then sets the server to record
    /// mode: it works as always, and each tool list and call is also written (secrets, card numbers and emails
    /// replaced) under your Geometer home. It stops by itself and the server goes back to pass. `--list` and
    /// `--delete <id>` manage what is kept. `--http <base-url>` runs a local forward proxy for a REST service: point
    /// your agent's base URL at it.
    Record {
        /// The server to record (a name from `geo mcp tools`).
        server: Option<String>,
        /// Every wrapped server of this project.
        #[arg(long)]
        all: bool,
        /// How long to record at most, such as 10m, 90s or 1h.
        #[arg(long = "for", default_value = "10m", value_name = "TIME")]
        length: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
        /// Show the recordings kept for this project.
        #[arg(long)]
        list: bool,
        /// Delete a recording (its id is in --list).
        #[arg(long, value_name = "ID")]
        delete: Option<String>,
        /// Record the requests and responses of a REST service: its base address, such as http://10.0.0.5:8080.
        #[arg(long, value_name = "BASE-URL")]
        http: Option<String>,
        /// With --http, the local address to listen on (default 127.0.0.1 and a free port; loopback only).
        #[arg(long, value_name = "ADDR")]
        listen: Option<String>,
    },
    /// Learn a twin, a simulated service, from recordings: `geo mcp twin <server or recording id…> [--name n]`.
    ///
    /// The twin is pack data kept in your Geometer home, never in the project. It is labelled "learned from N
    /// recorded calls on <date>"; anything the recordings do not show is answered "not simulated: not in the
    /// recording" and never made up. Use it with `geo mcp try --pack twin:<name>`.
    Twin {
        /// Recording ids (from `geo mcp record --list`), a server name for all its recordings, or a file.
        recordings: Vec<String>,
        /// The twin's name (default: the server's).
        #[arg(long)]
        name: Option<String>,
        /// Show the twins you have.
        #[arg(long)]
        list: bool,
    },
    /// Show the tools each wrapped server listed, and whether each reads or changes something.
    Tools {
        /// Only this server.
        server: Option<String>,
    },
    /// The proxy a wrapped entry starts (your assistant runs this, not you). Talks JSON-RPC on stdin and stdout.
    Proxy {
        #[arg(long)]
        name: String,
        /// The project folder the mode is looked up for (`geo mcp wrap` writes it; default: the folder it is started in).
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        pack: Option<String>,
        /// An HTTP MCP server, instead of a command.
        #[arg(long)]
        url: Option<String>,
        /// The server's command, after `--`.
        #[arg(last = true)]
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum RegressionCmd {
    /// Keep a problem as a check that cannot be edited.
    ///
    /// Saves the problem, the rule it broke and the steps to repeat it, in the store and as a file you can
    /// review under .geometer/regressions/ (or the same folder in your external settings folder).
    ///
    /// It shows what will be kept and asks yes or no. It needs you at a terminal and refuses without one;
    /// there is no option to skip the question.
    Keep {
        /// The problem's id.
        #[arg(value_name = "PROBLEM")]
        finding: String,
        /// Allow an outcome it did not show when recorded, as your own decision:
        /// <step>=<outcome> (for example retry=rejection for a fix that
        /// refuses a duplicate with 409). Repeatable.
        #[arg(long = "allow")]
        allow: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// List the checks kept for a project.
    List {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Read settings kept in this folder outside the project.
        #[arg(long)]
        declarations: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Re-run the project's kept checks on its current code.
    ///
    /// Exits 1 when any problem happens again, 2 when any could not be decided or no longer fits.
    Run {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Read settings kept in this folder outside the project.
        #[arg(long)]
        declarations: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ModelCmd {
    /// Show the current choice for each use, and the state of the free local model (the default
    /// for `geo model`).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Choose how Geometer gets model help: none, local, api or geometer.
    Use {
        /// none | local | api | geometer
        choice: String,
        /// proposals (rule suggestions) or check ("Check a model change"); default: both.
        #[arg(long)]
        scope: Option<String>,
        /// The model name (local default qwen3:8b).
        #[arg(long)]
        model: Option<String>,
        /// api: the OpenAI-compatible base URL, e.g. https://api.openai.com/v1
        #[arg(long)]
        base_url: Option<String>,
        /// api or geometer: read the key (or Geometer token) from this environment variable; it is
        /// kept protected, never in the setting file and never taken from the command line itself.
        #[arg(long)]
        key_env: Option<String>,
        /// api or geometer: read the key (or Geometer token) from standard input.
        #[arg(long)]
        key_stdin: bool,
        /// Spend limit per run, in US dollars (hosted choices; default 1).
        #[arg(long)]
        limit_usd: Option<f64>,
        /// Spend limit per run in tokens (when the price is unknown).
        #[arg(long)]
        limit_tokens: Option<u64>,
        /// Hosted choices send excerpts of your code to the provider: agree to that without asking.
        #[arg(long)]
        yes_send_code: bool,
        #[arg(long)]
        json: bool,
    },
    /// Take back what a hosted choice was given: the agreement that code goes to a provider (per
    /// use) and/or the stored key. The choice itself is changed with `geo model use`.
    Forget {
        /// The provider host as `geo model` shows it (for example api.openai.com).
        host: String,
        /// proposals or check (default: both).
        #[arg(long)]
        scope: Option<String>,
        /// Also delete the stored key for this host.
        #[arg(long)]
        key: bool,
    },
    /// Record a hosted model's price (US dollars per million tokens, input and output) so a money
    /// limit can bound it. Without a price only a token limit applies.
    Price {
        host: String,
        model: String,
        #[arg(long)]
        input_usd_per_mtok: f64,
        #[arg(long)]
        output_usd_per_mtok: f64,
    },
    /// Get the free local model: find your Ollama (or download the pinned official release into
    /// Geometer's home), check memory and disk, then download qwen3:8b with progress. Stop with
    /// Ctrl-C: it continues where it stopped.
    SetupLocal {
        #[arg(long, default_value = geo_host::model_setting::DEFAULT_LOCAL_MODEL)]
        model: String,
    },
    /// List all built-in plug-and-play open, proprietary, cloud, and local model providers
    /// along with local credential and consent readiness (never prints secrets).
    Providers {
        #[arg(long)]
        json: bool,
    },
    /// Show the Automatic Model Performance Ledger recorded across `geo bench`, `geo demo`,
    /// and `geo studio` runs (exact raw counts and observed USD cost per confirmed completion).
    Stats {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum RulesCmd {
    /// List suggested rules, where they came from and their review state.
    ///
    /// Also lists every rejected suggestion with its reason. Starts nothing. With --model, a model is also
    /// asked once (optional): its suggestions are checked like every other source, stay candidates, and the
    /// call is recorded (sizes, tokens, time, cost, outcome). Later runs, reviews and Explore reuse that
    /// answer and never call a model.
    Propose {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Model: `scripted` (a fixed set of answers, with
        /// --model-script), `ollama:<model>` (a local Ollama server, e.g.
        /// ollama:qwen3:8b), `openai:<model>@<base_url>` (your own OpenAI-compatible
        /// API) or `geometer:<model>`. A hosted model needs your consent
        /// (--allow-hosted-model). Cloud (`:cloud`) models are always refused.
        #[arg(long)]
        model: Option<String>,
        /// Script for the scripted backend (JSON: {"responses": [{"contains", "text"}]}).
        #[arg(long)]
        model_script: Option<PathBuf>,
        /// Ollama endpoint (default http://127.0.0.1:11434; loopback only).
        #[arg(long)]
        model_endpoint: Option<String>,
        /// Allow a non-loopback Ollama endpoint (an explicit user decision).
        #[arg(long)]
        allow_remote_endpoint: bool,
        /// Allow a hosted model for this run: text from your project leaves this machine
        /// (scope: rule suggestions). Consent stored with `geo model` also allows it.
        #[arg(long)]
        allow_hosted_model: bool,
        /// Environment variable holding the provider's API key (default GEO_MODEL_API_KEY,
        /// else the key saved with `geo model`).
        #[arg(long)]
        model_api_key_env: Option<String>,
        /// Extra trusted CA certificate (PEM) for the provider, for tests.
        #[arg(long)]
        model_ca: Option<PathBuf>,
        /// Testing only: connect to this host:port instead of the provider's address.
        #[arg(long, hide = true)]
        model_connect_to: Option<String>,
        /// Geometer gateway URL (default: GEO_MODEL_GATEWAY_URL; there is no hosted default yet).
        #[arg(long)]
        model_gateway_url: Option<String>,
        /// Budget: money in millionths of a US dollar (default 0: only free models).
        #[arg(long, default_value_t = 0)]
        max_cost_usd_micros: u64,
        /// Budget: prompt plus output tokens in all (required for a model whose price is unknown).
        #[arg(long)]
        max_total_tokens: Option<u32>,
        #[arg(long)]
        seed: Option<u64>,
        /// Budget: estimated prompt tokens (checked before the call).
        #[arg(long, default_value_t = 12000)]
        max_prompt_tokens: u32,
        /// Budget: output tokens.
        #[arg(long, default_value_t = 1500)]
        max_output_tokens: u32,
        /// Budget: seconds for the call.
        #[arg(long, default_value_t = 300)]
        model_timeout: u64,
    },
    /// Record your review of a suggested rule.
    ///
    /// Find the rule by id or the start of its digest. --accept says you read what it means, --enable-ci
    /// makes its problems fail `geo explore`, --reject withdraws it from Explore.
    Review {
        id: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        enable_ci: bool,
        #[arg(long, default_value = "")]
        note: String,
        /// Reviewer id (default: $USER).
        #[arg(long)]
        reviewer: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum WorkloadCmd {
    /// Replay a saved session in fresh isolated copies.
    ///
    /// Exits 0 when every run matches, 3 when it differed, 2 when it cannot be replayed.
    Replay {
        recipe: String,
        #[arg(long, default_value_t = 2)]
        times: usize,
        #[arg(long)]
        json: bool,
    },
    /// List the sessions Geometer can build for a project, and what is missing. Starts nothing.
    Import {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Session settings (default: .geometer/workloads.toml in the project).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Read settings from this folder instead of the project's .geometer/
        /// (tools, tasks, rules, sessions, and optionally a Compose file), for
        /// projects Geometer must not change.
        #[arg(long)]
        declarations: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Run saved sessions from a clean start.
    ///
    /// Exits 1 when an approved rule is broken, 2 when a step could not run.
    Run {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Session id (repeatable; a trailing * matches a prefix).
        #[arg(long = "recipe")]
        recipes: Vec<String>,
        /// Comma-separated session ids to run together (repeatable).
        #[arg(long = "compose")]
        compose: Vec<String>,
        /// Attempts per session.
        #[arg(long, default_value_t = 1)]
        repeat: usize,
        /// Stop repeating once real contention between workflows was observed.
        #[arg(long)]
        until_contention: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Read settings from this folder instead of the project's .geometer/
        /// (tools, tasks, rules, sessions, and optionally a Compose file), for
        /// projects Geometer must not change.
        #[arg(long)]
        declarations: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Show the plan for the project's services and what is missing. Starts nothing.
    Plan {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
        /// Print static agent discovery instead (model and MCP clients,
        /// configured endpoints, bindings covering them, gaps); starts nothing.
        #[arg(long)]
        agents: bool,
        /// Read settings from this folder instead of the project's .geometer/
        /// (tools, tasks, rules, sessions, and optionally a Compose file), for
        /// projects Geometer must not change.
        #[arg(long)]
        declarations: Option<PathBuf>,
    },
    /// Provision the project's dependencies and applications; prints the instance id.
    Up {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Reset the services to a clean start; exits 2 if the reset was incomplete.
    Reset { instance: String },
    /// Show an environment's services and how its last reset went.
    Status { instance: String },
    /// List recorded environments.
    List,
    /// Remove an environment and everything it owns.
    Down { instance: String },
    /// Run a shell command inside one service.
    Exec {
        instance: String,
        service: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        script: Vec<String>,
    },
}

fn print_receipt(r: &ResetReceipt) {
    println!("reset generation {}: {}", r.generation, if r.complete { "complete" } else { "INCOMPLETE" });
    for p in &r.participants {
        println!(
            "  {:<14} {:<17} {} {}",
            p.resource,
            p.method,
            if p.verified { "verified" } else { "UNVERIFIED" },
            p.detail
        );
    }
    for u in &r.unknown_state {
        println!("  unknown: {u}");
    }
}

/// Agents written with a framework (no server, Compose file or Dockerfile needed): the same read-only detection
/// `geo onboard` and `geo check` use, so every command finds the same agents.
fn framework_agent_lines(root: &std::path::Path) -> Vec<String> {
    geo_infer::frameworks::detect(root).map(|f| geo_infer::frameworks::describe(&f)).into_iter().collect()
}

fn print_agents(root: &std::path::Path, d: &AgentDiscovery) {
    let fw = framework_agent_lines(root);
    for l in &fw {
        println!("{l}");
    }
    if !fw.is_empty() {
        println!("  Geometer runs these itself: `geo onboard` shows how, `geo check` tries them.");
    }
    for a in &d.agents {
        println!(
            "agent {} ({}) in {}: models {:?}, MCP {:?}, endpoints {:?}, tools {:?}, model bindings {:?}",
            a.service.as_ref().map(|s| s.as_str()).unwrap_or("-"),
            a.ecosystem.as_str(),
            a.module,
            a.model_clients,
            a.mcp_clients,
            a.endpoints,
            a.tools.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
            a.models.iter().map(|m| m.as_str()).collect::<Vec<_>>()
        );
    }
    if d.agents.is_empty() && fw.is_empty() {
        println!("no agent found (no service calls a known model client, and no agent framework is used)");
    }
    for s in &d.mcp_servers {
        println!("MCP server {s}");
    }
    for g in &d.gaps {
        println!("GAP {}: {}", g.subject, g.reason);
    }
}

fn print_env_plan(s: &EnvironmentSpec) {
    println!("environment plan from {}", s.source);
    for sv in &s.services {
        println!(
            "  {:<14} {:<11} {:<24} version {} [{}] reset {}",
            sv.id,
            sv.kind.as_str(),
            if sv.image.is_empty() {
                sv.build_context.clone().map(|c| format!("build {c}")).unwrap_or_default()
            } else {
                sv.image.clone()
            },
            sv.version,
            sv.confidence.as_str(),
            sv.reset.as_str()
        );
        let unsupported: Vec<&str> = sv
            .capabilities
            .iter()
            .filter(|c| c.status == CapabilityStatus::Unsupported)
            .map(|c| c.capability.as_str())
            .collect();
        if !unsupported.is_empty() {
            println!("                 not provided: {}", unsupported.join(", "));
        }
    }
    for b in &s.bindings {
        println!("  binding {}={} ({})", b.variable, b.value, b.reason);
    }
    for g in &s.gaps {
        println!(
            "GAP [{}]{} {}: {}",
            g.capability.as_str(),
            if g.needs_human { " (needs input)" } else { "" },
            g.subject,
            g.reason
        );
    }
}

#[derive(Subcommand)]
enum ShellCmd {
    /// Re-attach a terminal to a running session.
    Attach { id: String },
    /// Stop a session: keep its transcript and remove its isolated copy.
    Stop { id: String },
    /// List sessions.
    List,
    /// Report whether the workspace changed since the session started.
    Revision { id: String },
    /// Run a command in a session without attaching.
    Exec {
        id: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Save a running session so it can be replayed.
    ///
    /// Keeps its recorded commands on a frozen copy of the workspace; outside inputs become parameters and
    /// secrets are not stored. Exits 2 when something missing blocks replay.
    Promote {
        id: String,
        /// Declare a manual step the session relied on (e.g. "logged in through the browser").
        #[arg(long)]
        manual: Vec<String>,
        #[arg(long)]
        json: bool,
    },
}

/// Before a command that runs sandboxes: enough disk, a running and
/// supported container runtime, each refused in plain words (R13).
fn require_runtime(h: &Home, json: bool) -> Result<()> {
    geo_host::app::disk::gate(&h.dir).map_err(|m| anyhow::anyhow!(m))?;
    match geo_host::docker::preflight() {
        Ok(_) => Ok(()),
        // Missing or stopped: offered in a terminal, a message with one next action elsewhere.
        Err(m) if geo_host::docker::is_missing_or_stopped(&m) => {
            docker_offer::settle(&geo_host::docker_setup::facts_from(Err(m)), json)
        }
        Err(m) => Err(anyhow::anyhow!(m)),
    }
}

/// After a check that could not run for want of Docker: in a terminal, offer to set it up (and run the command
/// again when that worked). Scripts and CI are not asked; they get the report, which says the one next action.
fn offer_docker_after(r: &geo_host::app::ci::CiReport, json: bool) -> Result<()> {
    if docker_offer::report_blocked_by_docker(&r.json) && docker_offer::interactive(json) {
        let f = geo_host::docker_setup::facts();
        if !f.ready {
            docker_offer::settle(&f, json)?;
        }
    }
    Ok(())
}

/// `geo model ...` (R18): the setting, and getting the free local model.
fn model_command(dir: &std::path::Path, cmd: ModelCmd, top_json: bool) -> Result<i32> {
    use geo_host::app::model::{self as am, ModelCtx};
    use geo_host::model_setting::{self as ms, SetOutcome, SetRequest};
    std::fs::create_dir_all(dir)?;
    let ctx = ModelCtx::from_process(dir);
    match cmd {
        ModelCmd::Status { json } => {
            let v = am::status(&ctx)?;
            if json || top_json {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(0);
            }
            print_model_status(&v);
            Ok(0)
        }
        ModelCmd::Use {
            choice,
            scope,
            model,
            base_url,
            key_env,
            key_stdin,
            limit_usd,
            limit_tokens,
            yes_send_code,
            json,
        } => {
            let key = if let Some(var) = key_env {
                Some(std::env::var(&var).with_context(|| format!("--key-env {var}: that variable is not set"))?)
            } else if key_stdin {
                let mut l = String::new();
                std::io::stdin().read_line(&mut l)?;
                Some(l.trim().to_string())
            } else {
                None
            };
            let limit = (limit_usd.is_some() || limit_tokens.is_some())
                .then(|| ms::Limit { usd_micros: limit_usd.map(|d| (d * 1e6).round() as u64), tokens: limit_tokens });
            let mut req = SetRequest { scope, choice, model, base_url, key, limit, consent: yes_send_code };
            loop {
                match am::set_setting(&ctx, &req)? {
                    SetOutcome::Saved(_) => break,
                    SetOutcome::NeedsConsent { host, notice } => {
                        use std::io::IsTerminal;
                        eprintln!("{notice}");
                        if !std::io::stdin().is_terminal() {
                            eprintln!(
                                "geo: nothing was changed. Run again with --yes-send-code to agree to this non-interactively."
                            );
                            return Ok(3);
                        }
                        eprint!("Send code excerpts to {host}? Type yes to agree: ");
                        let mut a = String::new();
                        std::io::stdin().read_line(&mut a)?;
                        if a.trim() != "yes" {
                            eprintln!("geo: nothing was changed.");
                            return Ok(3);
                        }
                        req.consent = true;
                    }
                }
            }
            let v = am::status(&ctx)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print_model_status(&v);
            }
            Ok(0)
        }
        ModelCmd::Forget { host, scope, key } => {
            let scopes: Vec<geo_host::models::Scope> = match scope.as_deref() {
                None | Some("both") => vec![geo_host::models::Scope::Proposals, geo_host::models::Scope::Check],
                Some(s) => vec![geo_host::models::Scope::parse(s).context("--scope: proposals or check")?],
            };
            let mut any = false;
            for sc in scopes {
                any |= geo_host::models::consent::revoke(dir, sc, &host).map_err(|e| anyhow::anyhow!(e))?;
            }
            if key {
                any |= geo_host::models::keys::delete(dir, &host).map_err(|e| anyhow::anyhow!(e))?;
            }
            println!("{}", if any { "Removed." } else { "There was nothing to remove for that host." });
            Ok(0)
        }
        ModelCmd::Price { host, model, input_usd_per_mtok, output_usd_per_mtok } => {
            let micros = |d: f64| (d * 1e6).round() as u64;
            geo_host::models::pricing::set(
                dir,
                &host,
                &model,
                geo_host::models::Pricing {
                    input_usd_micros_per_mtok: micros(input_usd_per_mtok),
                    output_usd_micros_per_mtok: micros(output_usd_per_mtok),
                },
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            println!("Recorded the price of {model} at {host}.");
            Ok(0)
        }
        ModelCmd::SetupLocal { model } => {
            let cancel = Arc::new(AtomicBool::new(false));
            let c2 = cancel.clone();
            ctrlc::set_handler(move || c2.store(true, Ordering::SeqCst)).ok();
            let mut last = String::new();
            let r = geo_host::local_model::setup(&ctx.local, dir, &model, &cancel, &mut |p| {
                if p.message != last {
                    eprintln!("{}", p.message);
                    last = p.message;
                }
            });
            match r {
                Ok(done) => {
                    println!(
                        "{} is ready.{}",
                        done.model,
                        if done.already_there { " (It was already on this computer.)" } else { "" }
                    );
                    println!("Choose it with: geo model use local");
                    Ok(0)
                }
                Err(geo_host::local_model::SetupError::Cancelled) => {
                    eprintln!("geo: stopped. What was downloaded is kept; run the command again to continue.");
                    Ok(130)
                }
                Err(e) => {
                    eprintln!("geo: {e}");
                    Ok(3)
                }
            }
        }
        ModelCmd::Providers { json } => {
            let probes = geo_models::providers::probe_providers(Some(dir));
            if json || top_json {
                println!("{}", serde_json::to_string_pretty(&probes)?);
                return Ok(0);
            }
            println!("Plug-and-Play Model Providers (open-weight, proprietary, cloud enterprise, and local)");
            println!("───────────────────────────────────────────────────────────────────────────────────");
            for p in &probes {
                let status = if p.local_no_consent_needed {
                    "LOCAL"
                } else if p.key_configured {
                    "READY"
                } else {
                    "KEY NEEDED"
                };
                println!(
                    "  [{:<10}] {:<24} {:<38} ({})",
                    status, p.provider.name, p.provider.spec_prefix, p.provider.protocol
                );
                if !p.provider.env_vars.is_empty() {
                    println!("               env: {} · {}", p.provider.env_vars.join(", "), p.key_source);
                }
            }
            let geo = own_command::own_command();
            println!("\nBenchmark any model live against a Charter:");
            println!("  {geo} bench geometer.yaml --model openrouter:meta-llama/llama-3.3-70b-instruct --allow-hosted-model");
            println!("Or manage keys & benchmarks visually in Geometer Studio:");
            println!("  {geo} studio");
            Ok(0)
        }
        ModelCmd::Stats { json } => {
            let entries = geo_models::ledger::load_entries(&geo_models::ledger::ledger_path(dir));
            let summaries = geo_models::ledger::summarize_entries(&entries);
            if json || top_json {
                println!("{}", serde_json::to_string_pretty(&summaries)?);
                return Ok(0);
            }
            if summaries.is_empty() {
                println!("No model benchmarks recorded yet. Run `geo demo`, `geo bench`, or `geo studio`.");
                return Ok(0);
            }
            println!("Automatic Model Performance Ledger (Count, Never Grade — {} run(s) recorded)", entries.len());
            println!("─────────────────────────────────────────────────────────────────────────────────────────");
            for s in &summaries {
                let cost = match s.cost_per_confirmed_usd {
                    Some(c) => format!("${c:.5}/ok"),
                    None => "unknown".into(),
                };
                println!(
                    "  {:<28} {:<24} {}/{} ok | {} held | {} blocked | {} viol | {}ms | {:<11} [{}]",
                    format!("{}:{}", s.provider, s.model).chars().take(28).collect::<String>(),
                    s.charter_id,
                    s.confirmed_completions,
                    s.tasks_attempted,
                    s.staff_assisted,
                    s.guard_blocked,
                    s.rule_violations,
                    s.median_wall_ms,
                    cost,
                    s.standing
                );
            }
            Ok(0)
        }
    }
}

fn print_model_status(v: &serde_json::Value) {
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").to_string();
    println!("Model help (no model is the default: Geometer then uses deterministic rule sources only)");
    for k in ["proposals", "check"] {
        let sc = &v["scopes"][k];
        let uses = s(&sc["uses"]);
        let uses = format!("{}{}:", uses[..1].to_uppercase(), &uses[1..]);
        println!("  {:<28} {}", uses, s(&sc["summary"]));
        println!(
            "  {:<28} from {}{}",
            "",
            s(&sc["source_words"]),
            if sc["choice"]["kind"] == "none" {
                "".into()
            } else if sc["ready"] == true {
                "; ready".to_string()
            } else {
                format!("; not ready: {}", s(&sc["note"]))
            }
        );
        if sc["choice"]["kind"] == "api" || sc["choice"]["kind"] == "geometer" {
            println!("  {:<28} spend limit: {}", "", s(&sc["limit_words"]));
        }
    }
    let l = &v["local"];
    let ollama = match l["ollama"].as_str() {
        Some("running") => "Ollama is running".to_string(),
        Some("installed") => "Ollama is installed (Geometer starts it when needed)".to_string(),
        Some("managed") => "Geometer's own Ollama download is in place".to_string(),
        _ => "Ollama is not installed (`geo model setup-local` downloads the pinned official release)".to_string(),
    };
    println!(
        "Free local model: {ollama}; {} is {}.",
        s(&l["model"]),
        if l["model_on_disk"] == true { "on this computer" } else { "not downloaded yet" }
    );
    for a in l["advice"].as_array().into_iter().flatten() {
        println!("  note: {}", s(a));
    }
    if v["geometer"]["available"] != true {
        println!("Geometer models (paid): not available yet.");
    }
}

fn home(cli_home: &Option<PathBuf>) -> Result<Home> {
    Home::open(&cli_home.clone().unwrap_or_else(Home::default_dir))
}

/// `--answer id=text` pairs: remembered for the project (each is a counted setup intervention).
fn apply_answers(h: &geo_host::Home, path: &std::path::Path, answers: &[String]) -> Result<()> {
    for a in answers {
        let (id, text) = a.split_once('=').with_context(|| format!("--answer expects <id>=<text>, got {a}"))?;
        geo_host::infer::answer(h, path, id, text)?;
    }
    Ok(())
}

fn print_onboarding(r: &serde_json::Value) {
    println!("Inferred by Geometer (nothing was written to the project):");
    for t in r["inferred"]["tools"].as_array().into_iter().flatten() {
        if t["id"] == "in_process" {
            // ADR-0042: the agent's own tools, inside its process, reached through the framework's hook.
            println!(
                "  the agent's own tools, inside its process (observed through the framework's hook, effects not confirmed): {} tools ({} read, {} change something, {} unclear){}",
                t["operations"],
                t["reads"],
                t["effects"],
                t["unknown"],
                if t["observed"] == true { "" } else { " [from files only]" }
            );
            continue;
        }
        println!(
            "  outside service {} at {}: {} calls ({} read, {} change something, {} unclear){}",
            t["id"].as_str().unwrap_or(""),
            t["host"].as_str().unwrap_or(""),
            t["operations"],
            t["reads"],
            t["effects"],
            t["unknown"],
            if t["observed"] == true { "" } else { " [from files only]" }
        );
    }
    for m in r["inferred"]["models"].as_array().into_iter().flatten() {
        println!(
            "  model endpoint {} at {}: answered by a scripted stand-in",
            m["id"].as_str().unwrap_or(""),
            m["host"].as_str().unwrap_or("")
        );
    }
    for t in r["inferred"]["tasks"].as_array().into_iter().flatten() {
        println!(
            "  task {} in {} ({}, {}): {}",
            t["id"].as_str().unwrap_or(""),
            t["agent"].as_str().unwrap_or(""),
            t["source"].as_str().unwrap_or(""),
            t["confidence"].as_str().unwrap_or(""),
            t["run"].as_str().unwrap_or("")
        );
    }
    for c in r["inferred"]["candidate_rules"].as_array().into_iter().flatten() {
        println!("  candidate rule (not reviewed): {} at most once per request", c.as_str().unwrap_or(""));
    }
    for l in geo_host::infer::merge_lines(r) {
        println!("  merge: {l}");
    }
    let assumed = r["assumptions"].as_array().map_or(0, |a| a.len());
    if assumed > 0 {
        println!("  {assumed} assumption(s), listed in --json under \"assumptions\"");
    }
    if let Some(q) = r["question"].as_object() {
        println!("\n{}:", q["title"].as_str().unwrap_or("One question"));
        for i in q["items"].as_array().into_iter().flatten() {
            println!("  {} Suggested: {}", i["ask"].as_str().unwrap_or(""), i["suggested"].as_str().unwrap_or(""));
            println!("    why: {}", i["why"].as_str().unwrap_or(""));
            println!("    answer with: --answer {}=<text>", i["id"].as_str().unwrap_or(""));
        }
    }
}

fn print_graph(g: &ProjectGraph) {
    println!("revision {}", g.revision.digest);
    for m in &g.modules {
        println!(
            "module {} ({}) {}  toolchain {} {} [{}] via {}",
            m.id,
            m.ecosystem.as_str(),
            m.path,
            m.toolchain.runtime,
            m.toolchain.version,
            m.toolchain.confidence.as_str(),
            m.toolchain.image
        );
        if let Some(f) = m.facts.iter().find(|f| f.kind == "package_manager" && f.detail.contains("(because ")) {
            println!(
                "  package manager: {}  (change it with: geo decide --module {} --subject 'package manager' --choice <name>)",
                f.detail, m.id
            );
        }
        for t in g.targets.iter().filter(|t| t.module == m.id) {
            println!(
                "  {:<8} {}  (cwd {}, reports {})",
                t.kind.as_str(),
                t.command.join(" "),
                t.cwd,
                t.reports.join(",")
            );
        }
    }
    for a in &g.ambiguities {
        println!("AMBIGUOUS {} {}: {} ({})", a.module, a.subject, a.choices.join(" | "), a.reason);
        println!(
            "  Geometer cannot tell from the project. Recommended: {}. Say so with: geo decide --module {} --subject '{}' --choice {}",
            a.choices.first().map(String::as_str).unwrap_or(""),
            a.module,
            a.subject,
            a.choices.first().map(String::as_str).unwrap_or("<one of the above>")
        );
    }
    for gap in &g.gaps {
        println!(
            "GAP [{}]{} {}: {}",
            gap.capability.as_str(),
            if gap.needs_human { " (needs input)" } else { "" },
            gap.subject,
            gap.reason
        );
    }
}

fn report_json(r: &run::RunReport) -> serde_json::Value {
    let enc = |b: Vec<u8>| serde_json::from_slice::<serde_json::Value>(&b).unwrap();
    serde_json::json!({
        "campaign": r.campaign,
        "graph": enc(r.graph.encode()),
        "runs": r.runs.iter().map(|x| enc(x.encode())).collect::<Vec<_>>(),
        "skipped": r.skipped.iter().map(|(t, w)| serde_json::json!({"target": t.as_str(), "reason": w})).collect::<Vec<_>>(),
        "cancelled": r.cancelled,
        "observation": r.observation.iter().map(|o| serde_json::json!({
            "service": o.service,
            "adapter": o.adapter,
            "statements": o.statements,
            "committed": o.committed,
            "aborted": o.aborted,
            "unknown": o.unknown,
            "transactions_committed": o.transactions_committed,
            "transactions_rolled_back": o.transactions_rolled_back,
            "dropped": o.dropped,
            "rejected": o.rejected,
            "disconnected": o.disconnected,
            "complete": o.complete(),
        })).collect::<Vec<_>>(),
    })
}

/// The hosted-model settings of a run, from the command line.
fn hosted_options(
    allow: bool,
    key_env: Option<String>,
    ca_file: Option<PathBuf>,
    connect_to: Option<String>,
    gateway_url: Option<String>,
) -> geo_host::models::Hosted {
    geo_host::models::Hosted { allow, key_env, ca_file, connect_to, gateway_url, ..Default::default() }
}

/// A model and its version, or the plain statement that the version cannot be verified.
fn version_words(m: &serde_json::Value) -> String {
    let name = m["identity"].as_str().or_else(|| m["model"].as_str()).unwrap_or("?");
    match m["revision"].as_str() {
        Some(r) => format!("{name} (version {r})"),
        None => format!("{name} (version cannot be verified)"),
    }
}

/// The estimate shown before a check starts.
fn print_estimate(e: &serde_json::Value) {
    let t = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    if let Some(f) = e["from"]["identity"].as_str() {
        println!("Current model: {f}");
    } else {
        println!("Current model: the project's recorded stand-in");
    }
    println!("New model: {}", t(&e["to"]["identity"]));
    println!("{}", t(&e["estimate"]["words"]));
}

/// The plan of a stability check: what would run, against which rules, and the budget.
fn print_stability_plan(p: &serde_json::Value) {
    let t = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    println!("{}", t(&p["words"]));
    println!("\nRules your agent is held to:");
    for c in p["commitments"].as_array().cloned().unwrap_or_default() {
        println!("  {}", t(&c["words"]));
    }
    println!("  ({})", t(&p["commitments_note"]));
    println!("\nVariations:");
    for v in p["variations"].as_array().cloned().unwrap_or_default() {
        match v["reason"].as_str() {
            Some(why) => println!("  - {}: not run ({why})", t(&v["words"])),
            None => println!("  - {}", t(&v["words"])),
        }
    }
}

/// A stability check's result: per task and variation, the departures with what came before them.
fn print_stability(r: &serde_json::Value) {
    let t = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    println!("{}", t(&r["headline"]));
    println!("\nModel checked: {}", version_words(&r["model"]));
    if !r["candidate"].is_null() {
        println!("Other model: {}", version_words(&r["candidate"]));
    }
    for s in r["scenarios"].as_array().cloned().unwrap_or_default() {
        println!("\nTask {}:", t(&s["scenario"]));
        if let Some(why) = s["reason"].as_str() {
            println!("  not run: {why}");
        }
        for v in s["variations"].as_array().cloned().unwrap_or_default() {
            println!("  - {}: {}", t(&v["variation"]["words"]), t(&v["words"]));
            for d in v["departures"].as_array().cloned().unwrap_or_default() {
                println!(
                    "      broke: {} (version {} in force at that moment)",
                    t(&d["words"]["rule"]),
                    d["commitment_version"]
                );
                for x in d["observed"].as_array().cloned().unwrap_or_default() {
                    println!("      seen: {}", t(&x));
                }
                println!("      call: {}", t(&d["words"]["call"]));
                for x in d["preceding"].as_array().cloned().unwrap_or_default() {
                    println!("      before it: {}", t(&x));
                }
                for x in d["inferred"].as_array().cloned().unwrap_or_default() {
                    println!("      possible explanation (not established): {}", t(&x));
                }
                for x in d["gaps"].as_array().cloned().unwrap_or_default() {
                    println!("      not known: {}", t(&x));
                }
                println!("      run again: {}", t(&d["replay_words"]));
                if let Some(dir) = d["case"]["declarations"].as_str() {
                    println!("      isolated case: geo explore {} --declarations {dir}", t(&r["root"]));
                }
            }
        }
    }
    println!();
    for c in r["claims"].as_array().cloned().unwrap_or_default() {
        println!("{}", t(&c));
    }
}

/// The two experiments of a model-change check, each labelled for what it can and cannot show.
fn print_model_upgrade(r: &serde_json::Value) {
    let t = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    println!("{}", t(&r["headline"]));
    println!("\nCurrent model: {}", version_words(&r["from"]));
    println!("New model: {}", version_words(&r["to"]));
    println!("\nRecorded-output replay (application regression; not about the new model), {}:", t(&r["from"]["model"]));
    for s in r["recorded_output_replay"]["scenarios"].as_array().cloned().unwrap_or_default() {
        println!(
            "  {}: {} (criterion {})",
            t(&s["scenario"]),
            t(&s["state"]),
            if s["criterion_met"] == true { "met" } else { "not met" }
        );
    }
    println!(
        "\nFresh calls to {} ({}), seeds {}:",
        t(&r["to"]["model"]),
        r["to"]["revision"].as_str().unwrap_or("no revision"),
        r["to"]["seeds"]
    );
    for s in r["fresh_calls"]["scenarios"].as_array().cloned().unwrap_or_default() {
        let words = match s["class"].as_str().unwrap_or("") {
            "baseline_varies" => {
                "the current model itself varies here (nothing is said about the new model)".to_string()
            }
            "not_run" => "not run".to_string(),
            c => c.to_string(),
        };
        println!("  {}: {}", t(&s["scenario"]), words);
        if let Some(d) = s["baseline"]["detail"].as_array() {
            for x in d {
                println!("      current model: {}", t(x));
            }
        } else if let Some(d) = s["baseline"]["detail"].as_str() {
            println!("      current model: {d}");
        }
        for x in s["samples"].as_array().cloned().unwrap_or_default() {
            println!("    seed {}: {}", x["seed"], t(&x["class"]));
            for d in x["differences"].as_array().cloned().unwrap_or_default() {
                println!("      {}", t(&d));
            }
            for v in x["violated"].as_array().cloned().unwrap_or_default() {
                println!("      violated: {}", t(&v));
            }
            if let Some(why) = x["reason"].as_str() {
                println!("      {why}");
            }
        }
    }
    let u = &r["usage"];
    println!(
        "\nBudget used: {} call(s), {} prompt + {} output tokens{}, {} ms in the model, cost {}",
        u["calls"],
        u["prompt_tokens"],
        u["output_tokens"],
        if u["estimated"] == true { " (estimated)" } else { "" },
        u["provider_ms"],
        if u["cost_unknown"] == true {
            "unknown (billed by your provider)".to_string()
        } else {
            format!("{} micro-USD", u["cost_usd_micros"])
        }
    );
    for c in r["claims"].as_array().cloned().unwrap_or_default() {
        println!("  {}", t(&c));
    }
}

fn main() {
    // A runtime installed outside the usual places (Colima, Homebrew's folder) is found by every check.
    geo_host::docker_setup::adopt_runtime_env();
    let code = match real_main() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("geo: {e:#}");
            3
        }
    };
    std::process::exit(code);
}

/// What `geo --help` shows: the commands most people use, in the order they are met.
const EVERYDAY: [&str; 8] = ["studio", "check", "status", "practice", "replay", "verify", "regression", "guard"];

/// `geo help --all` groups every command. Each (visible) command is in exactly one group; names and flags are
/// what they always were.
const GROUPS: [(&str, &[&str]); 6] = [
    ("Design (draw a system and its rules)", &["studio", "demo", "init"]),
    (
        "Explore (find problems in your agent)",
        &["challenge", "check", "ci", "explore", "replay", "shrink", "verify", "regression", "stability", "model-upgrade", "bench"],
    ),
    ("Guard (watch what agents do right now)", &["guard", "lease", "kernel", "byoc", "deploy", "logs", "upgrade"]),
    (
        "Prove (say what was checked, and keep the record)",
        &["charter", "check-level", "map", "effects", "report", "explain", "review", "improve", "assurance", "assessment", "certificate", "prove", "decisions"],
    ),
    ("This computer", &["status", "practice", "skill", "mcp", "model", "doctor", "gc"]),
    ("Advanced", &["inspect", "onboard", "run", "rules", "workload", "decide", "env", "shell", "bundle", "rollback"]),
];

/// True for `geo help --all`, `geo --help-all` and `geo help all`.
fn wants_all_commands(args: impl Iterator<Item = String>) -> bool {
    let a: Vec<String> = args.collect();
    matches!(
        a.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["help", "--all"] | ["--help-all"] | ["help", "all"]
    )
}

/// A command's one-line description: its short description, cut to fit one line.
fn one_line(about: &str) -> String {
    let mut s: String = about.trim_end_matches('.').replace(['{', '}'], "");
    if s.chars().count() > 70 {
        s = s.chars().take(67).collect::<String>().trim_end().to_string() + "...";
    }
    s
}

/// The text for the top of `geo --help`: the everyday commands, once. With `all`, every command by group.
fn grouped_help(cmd: &clap::Command, all: bool) -> String {
    let about = |name: &str| {
        cmd.get_subcommands()
            .find(|c| c.get_name() == name)
            .map(|c| one_line(&c.get_about().map(|a| a.to_string()).unwrap_or_default()))
            .unwrap_or_default()
    };
    let row = |name: &str| format!("  {name:<14} {}\n", about(name));
    let mut out = String::from("{about-with-newline}\nUsage: {usage}\n\n");
    if all {
        for (i, (group, names)) in GROUPS.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&format!("{group}:\n"));
            for n in *names {
                out.push_str(&row(n));
            }
        }
    } else {
        out.push_str("Everyday:\n");
        for n in EVERYDAY {
            out.push_str(&row(n));
        }
        out.push_str("\nMore: geo help --all\n");
    }
    out.push_str("\nRun `geo <command> --help` for a command's options.\n\nOptions:\n{options}\n");
    out
}

/// What `geo check` shows while it works: one line per stage instead of the engine's log. `--verbose` (or
/// GEO_PROGRESS=1) shows the full log instead.
struct Stages {
    verbose: bool,
    stage: std::cell::Cell<&'static str>,
    tries: std::cell::Cell<u32>,
}

impl Stages {
    fn new(verbose: bool) -> Self {
        Stages {
            verbose: verbose || std::env::var_os("GEO_PROGRESS").is_some(),
            stage: std::cell::Cell::new(""),
            tries: std::cell::Cell::new(0),
        }
    }
    fn quiet(&self) -> bool {
        !self.verbose
    }
    /// The stage a log line belongs to, from how the engine words it.
    fn stage_of(line: &str) -> &'static str {
        let l = line.trim_start();
        if l.starts_with("trial ") {
            "Trying faults"
        } else if l.starts_with("finding ") {
            "Saving replays"
        } else if l.starts_with("kept checks") {
            "Re-running your kept checks"
        } else if l.starts_with("building")
            || l.starts_with("tool ")
            || l.starts_with("run id")
            || l.starts_with("agent")
        {
            "Running your agent"
        } else {
            "Getting ready"
        }
    }
    fn line(&self, l: &str) {
        if l.trim_start().starts_with("trial ") {
            self.tries.set(self.tries.get() + 1);
        }
        let s = Self::stage_of(l);
        // Stages only move forward; a late stray line never moves the display back.
        const ORDER: [&str; 5] =
            ["Getting ready", "Running your agent", "Trying faults", "Saving replays", "Re-running your kept checks"];
        let rank = |x: &str| ORDER.iter().position(|o| *o == x).unwrap_or(0);
        if self.stage.get().is_empty() || rank(s) > rank(self.stage.get()) {
            self.stage.set(s);
            eprintln!("{s}...");
        }
    }
}

/// `geo check` in plain words: one verdict, the problems (the same problem in several agents once), the next
/// command, and how much was tried.
/// The check's text in the project's own words (its chosen or guessed domain).
fn in_domain(cli_home: &Option<PathBuf>, j: &serde_json::Value, text: String) -> String {
    match (home(cli_home), j["project"].as_str()) {
        (Ok(h), Some(root)) => geo_host::domain::apply(geo_host::domain::for_root(&h, root), &text),
        _ => text,
    }
}

/// `--pack twin:<name>` for a check: only twins can be asked for. The payments pack is
/// used by itself when the project talks to Stripe or Adyen.
fn ask_for_twins(pack: &[String]) -> Result<()> {
    for p in pack {
        anyhow::ensure!(
            p.starts_with("twin:") && p.len() > 5,
            "`--pack {p}`: a check takes a twin you learned, as `--pack twin:<name>` (`geo mcp twin --list` shows them). The payments pack is used by itself when the project talks to Stripe or Adyen."
        );
    }
    geo_host::mcp_record::ask_for(pack.to_vec());
    Ok(())
}

/// What a twin answered in this check, in words: which tool, learned from how many recorded calls, and how many calls
/// fell outside the recording.
fn twin_lines(j: &serde_json::Value) -> String {
    let mut o = String::new();
    for t in j["twins"].as_array().into_iter().flatten() {
        let (tool, label) = (t["tool"].as_str().unwrap_or(""), t["label"].as_str().unwrap_or(""));
        o.push_str(&format!("{tool} was answered by a twin {label}.\n"));
        let calls: Vec<String> = t["unsimulated_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| format!("{} (x{})", c["call"].as_str().unwrap_or(""), c["times"]))
            .collect();
        if !calls.is_empty() {
            o.push_str(&format!(
                "  Calls the recording does not show were answered \"{}\": {}. Those runs are couldn't-tell for that call, never a pass.\n",
                geo_infer::twin::UNSEEN,
                calls.join(", ")
            ));
        }
    }
    o
}

fn render_check(j: &serde_json::Value, exit: i32, st: &Stages, verbose: bool) -> String {
    let s = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    type Group = (String, Vec<(String, String)>); // title, (agent, id)
    let mut gating: Vec<Group> = Vec::new();
    let mut suggested: Vec<Group> = Vec::new();
    for p in j["problems"].as_array().into_iter().flatten() {
        let list = if p["gating"] == true { &mut gating } else { &mut suggested };
        let key = format!("{}|{}", s(&p["rule"]), s(&p["headline"]));
        let entry = (s(&p["agent"]), s(&p["id"]));
        match list.iter_mut().find(|g| g.0 == key) {
            Some(g) => g.1.push(entry),
            None => list.push((key, vec![entry])),
        }
    }
    let title = |key: &str| key.split_once('|').map(|x| x.1).unwrap_or(key).to_string();
    let agents_of = |g: &Group| {
        let mut a: Vec<String> = g.1.iter().map(|x| x.0.clone()).filter(|x| !x.is_empty()).collect();
        a.sort();
        a.dedup();
        a
    };
    let mut o = String::new();
    let all_agents: std::collections::BTreeSet<String> = gating.iter().flat_map(&agents_of).collect();
    let n = gating.len();
    let verdict = match exit {
        0 => "No problems found in what was tried.".to_string(),
        1 if n == 1 => {
            let na = agents_of(&gating[0]).len();
            format!(
                "Found 1 problem{}: {}",
                if na > 1 { format!(" in {na} agents") } else { String::new() },
                title(&gating[0].0).trim_end_matches('.').to_string() + "."
            )
        }
        1 => format!(
            "Found {n} problems{}.",
            if all_agents.len() > 1 { format!(" in {} agents", all_agents.len()) } else { String::new() }
        ),
        2 if j["situation_result"].as_str().is_some_and(|t| t.contains("no rule broke")) => {
            "Held: no rule broke with that fault at that tool.".to_string()
        }
        2 => "Not enough evidence to say.".to_string(),
        // The agent never started, or no run reached a tool call: nothing was tried, so never "no problems".
        _ if j["agent_not_run"] == "start_failed" => "Couldn't run: your agent failed at start.".to_string(),
        _ if j["agent_not_run"] == "no_tool_calls" => "Couldn't tell: the agent made no tool calls.".to_string(),
        // Only the project's own test commands could not run: say what else was found, and what was not run.
        _ if couldnt_run_only(j) => format!(
            "No problems found in what was tried, but {} of the project's own test command(s) could not run (details below).",
            j["infrastructure"].as_array().map_or(0, |a| a.len())
        ),
        _ => "Geometer could not finish the check.".to_string(),
    };
    o.push_str(&format!("{verdict}\n"));
    if let Some(t) = j["situation_result"].as_str() {
        o.push_str(&format!("{t}\n"));
    }
    o.push_str(&twin_lines(j));
    if exit == 1 && n > 1 {
        for g in &gating {
            o.push_str(&format!("\n  Problem: {}\n", title(&g.0)));
            push_where(&mut o, g, &agents_of(g));
        }
    } else if exit == 1 {
        push_where(&mut o, &gating[0], &agents_of(&gating[0]));
    }
    if !suggested.is_empty() {
        o.push_str("\nSuggestions (they do not fail the check):\n");
        for g in &suggested {
            o.push_str(&format!("  {}\n", title(&g.0)));
        }
    }
    for m in j["missing"].as_array().into_iter().flatten() {
        o.push_str(&format!("\nMissing: {}\n", s(m)));
    }
    let blocked = docker_offer::report_blocked_by_docker(j);
    for m in j["infrastructure"].as_array().into_iter().flatten() {
        let m = s(m);
        if geo_host::docker::is_missing_or_stopped(&m) {
            // What is wrong and the one next action, as the workspace card says it.
            let f = geo_host::docker_setup::facts_from(Err(m));
            o.push_str(&format!("\n{}\n", docker_offer::script_message(&f)));
            continue;
        }
        let said = m.starts_with("Couldn't run: ") || geo_host::app::outcome::is_agent_not_run(&m);
        o.push_str(&format!("\n{}\n", if said { m } else { format!("Could not run: {m}") }));
    }
    // Three short lines by default; the full account with --verbose.
    let notes = if verbose { "in_process_detail" } else { "in_process" };
    for n in j[notes].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
        o.push_str("\nAbout the agent's own tools:\n");
        for line in n.lines() {
            o.push_str(&format!("  {line}\n"));
        }
    }
    if let Some(id) = gating.first().and_then(|g| g.1.first()).map(|x| x.1.clone()) {
        o.push_str(&format!("\nNext: fix the code, then run  geo verify {id}  (Check my fix)\n"));
        o.push_str(&format!("Optional: geo replay {id}  shows the problem happening again.\n"));
    } else if blocked {
        // The message above already ends with the one next action.
        return o;
    } else if !j["agent_not_run"].is_null() {
        o.push_str("\nNext: fix the agent so its task reaches a tool, then run  geo check  again.\n");
    } else if exit >= 2 {
        o.push_str("\nNext: run  geo doctor  (checks what Geometer needs)\n");
    } else {
        o.push_str("\nNext: run  geo status  (what Guard does with your agents' actions now)\n");
    }
    let never: Vec<String> = j["approved_rules_not_exercised"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    o.push_str(&format!(
        "\nTried: {} fault run{}.\nNot tried: {} approved rule{} that no run reached.\n",
        st.tries.get(),
        if st.tries.get() == 1 { "" } else { "s" },
        never.len(),
        if never.len() == 1 { "" } else { "s" }
    ));
    if verbose && !never.is_empty() {
        o.push_str(&format!("Rules not reached: {}\n", never.join(", ")));
    }
    o
}

/// Every infrastructure line is "Couldn't run: ..." for one of the project's own test commands.
fn couldnt_run_only(j: &serde_json::Value) -> bool {
    let a = j["infrastructure"].as_array().cloned().unwrap_or_default();
    !a.is_empty() && a.iter().all(|m| m.as_str().is_some_and(|m| m.starts_with("Couldn't run: ")))
}

fn push_where(o: &mut String, g: &(String, Vec<(String, String)>), agents: &[String]) {
    if !agents.is_empty() {
        o.push_str(&format!("  In {}\n", agents.join(" and ")));
    }
    let ids: Vec<String> = g.1.iter().map(|x| x.1.clone()).collect();
    o.push_str(&format!("  Problem id{}: {}\n", if ids.len() == 1 { "" } else { "s" }, ids.join(", ")));
}

/// Runs the automatic checks for `geo ci` and `geo check`: one engine, one exit code, one set of report files.
#[allow(clippy::too_many_arguments)]
/// After the result is shown: let the check finish saving a replay of each problem (for "Check my fix" later).
fn finish_recordings(cli_home: &Option<PathBuf>, r: &geo_host::app::ci::CiReport) {
    let (Ok(h), Some(id)) = (home(cli_home), r.json["check"].as_str()) else { return };
    if !progress_quiet(false) && r.json["problems"].as_array().is_some_and(|p| !p.is_empty()) {
        eprintln!("Saving a replay of each problem... (you can read the result above now)");
    }
    let _ = geo_host::app::jobs::wait(&h, id, Duration::from_millis(200));
}

#[allow(clippy::too_many_arguments)] // one call per command (ci, check, practice); a struct would only rename them
fn run_ci(
    cli_home: &Option<PathBuf>,
    path: &std::path::Path,
    json: bool,
    report: Option<PathBuf>,
    junit: Option<PathBuf>,
    budget: Option<u64>,
    declarations: Option<PathBuf>,
    require_exercised: bool,
    assessment: Option<PathBuf>,
    stages: Option<&Stages>,
    baselines: bool,
    fault: Option<(String, String)>,
) -> Result<geo_host::app::ci::CiReport> {
    let h = home(cli_home)?;
    let root = path.canonicalize().with_context(|| format!("{}", path.display()))?;
    let o = geo_host::app::ci::CiOptions {
        budget_secs: budget,
        kind: None,
        declarations,
        require_exercised,
        baselines,
        fault,
    };
    let quiet = progress_quiet(json);
    let mut r = geo_host::app::ci::run(&h, &root, &o, &|l| match stages {
        Some(s) => s.line(l),
        None if !quiet => eprintln!("{l}"),
        None => {}
    })?;
    // Plan section 9: the summary says what Guard does with each action, not only what failed. The exit code is
    // already decided and stays as it is.
    r.json["autonomy_progress"] = status::progress_for(&h, &root);
    // ADR-0046: the report is a release artifact; a requested one that could not be written is never silent.
    if let Some(dir) = &assessment {
        let a = geo_host::assessment::for_ci(&h, r.json["check"].as_str(), dir);
        if a.get("error").is_some() && r.exit_code == 0 {
            r.exit_code = 3;
            r.json["exit_code"] = serde_json::json!(3);
        }
        r.json["assessment"] = a;
    }
    if let Some(p) = &report {
        std::fs::write(p, serde_json::to_vec_pretty(&r.json)?)?;
    }
    if let Some(p) = &junit {
        std::fs::write(p, &r.junit)?;
    }
    Ok(r)
}

fn real_main() -> Result<i32> {
    use clap::{CommandFactory, FromArgMatches};
    let version: &'static str = Box::leak(
        match geo_host::bundle::COMMIT {
            "unknown" | "" => env!("CARGO_PKG_VERSION").to_string(),
            commit => {
                let short = &commit[..commit.len().min(7)];
                format!("{} ({short})", env!("CARGO_PKG_VERSION"))
            }
        }
        .into_boxed_str(),
    );
    let mut command = Cli::command().version(version);
    let all = wants_all_commands(std::env::args().skip(1));
    let template = grouped_help(&command, all);
    command = command.help_template(template);
    if all {
        println!("{}", command.render_help());
        return Ok(0);
    }
    let cli = Cli::from_arg_matches(&command.get_matches())?;
    let Some(cmd) = cli.cmd else {
        let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        print!("{}", status::bare(&cli.home, &here));
        return Ok(0);
    };
    // R13: an installed Geometer checks its adapter bundle before doing work.
    // A mismatch is refused in words, with the fix. (Doctor and rollback
    // exist to repair, so they run regardless; a development build has no
    // bundle and nothing is checked.)
    if !matches!(
        cmd,
        Cmd::Rollback { .. }
            | Cmd::Deploy { .. }
            | Cmd::Logs { .. }
            | Cmd::Upgrade { .. }
            | Cmd::Byoc { .. }
            | Cmd::Bundle { .. }
            | Cmd::App { cmd: AppCmd::Worker { .. } }
            | Cmd::App { cmd: AppCmd::ExampleAdapter { .. } }
            | Cmd::Doctor(..)
            | Cmd::Init(..)
            | Cmd::Charter { .. }
            | Cmd::Lease { .. }
            | Cmd::Kernel { .. }
            | Cmd::CheckLevel { .. }
            | Cmd::Report { .. }
            | Cmd::Explain { .. }
            | Cmd::Bench { .. }
            | Cmd::Demo { .. }
            | Cmd::Challenge { .. }
            | Cmd::Skill { .. }
            | Cmd::Map(..)
            | Cmd::Effects(..)
            | Cmd::Check { affected_preview: true, .. }
            | Cmd::Studio { .. }
            | Cmd::Review { .. }
            | Cmd::Improve { .. }
            | Cmd::Assurance { .. }
    ) && let Some(msg) = geo_host::bundle::verify().message()
    {
        eprintln!("geo: {msg}");
        return Ok(3);
    }
    match cmd {
        Cmd::Inspect { path, json } => {
            let h = home(&cli.home)?;
            let root = path.canonicalize().with_context(|| format!("{}", path.display()))?;
            let g = geo_discover::discover(&root, &run::load_decisions(&h, &root)?)?;
            if json {
                println!("{}", String::from_utf8(g.encode())?);
            } else {
                print_graph(&g);
                let fw = framework_agent_lines(&root);
                for l in &fw {
                    println!("agents: {l}");
                }
                if !fw.is_empty() {
                    println!("  see them with `geo env plan --agents`; `geo onboard` shows how Geometer runs them");
                }
            }
            Ok(if g.ambiguities.is_empty() { 0 } else { 2 })
        }
        Cmd::Onboard { path, json, declarations, answers, save_declarations } => {
            let h = home(&cli.home)?;
            apply_answers(&h, &path, &answers)?;
            if let Some(dest) = &save_declarations {
                for f in geo_host::infer::export(&h, &path, declarations.as_deref(), dest)? {
                    eprintln!("saved {}", f.display());
                }
            }
            let r = geo_host::infer::preview(&h, &path, declarations.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print_onboarding(&r);
            }
            Ok(if r["question"].is_null() { 0 } else { 2 })
        }
        Cmd::Explore {
            path,
            json,
            budget,
            agent,
            declarations,
            strategy,
            seed,
            depth,
            trials,
            random_trials,
            scenario,
            answers,
            save_declarations,
            adapter_explore,
        } => {
            if let Some(opts) = adapter_explore.into_options(strategy.as_deref(), Some(trials), Some(depth), seed)? {
                let quiet = progress_quiet(json);
                let r = geo_host::adapter_run::explore_adapter(&opts, &|l| {
                    if !quiet {
                        eprintln!("{l}");
                    }
                })?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else {
                    println!(
                        "adapter {} ({}): {} trial(s), outcome {}",
                        r.adapter, r.strategy, r.trials_run, r.outcome
                    );
                    if let Some(conf) = &r.conformance {
                        println!("  conformance: {}", if conf["passed"] == true { "passed" } else { "FAILED" });
                    }
                    for f in &r.findings {
                        println!(
                            "FINDING {} [{}] {}: {} (schedule: {})",
                            f.rule,
                            f.intent,
                            f.trial,
                            f.detail,
                            f.schedule.join(" ")
                        );
                    }
                    if let Some(s) = &r.shrunk {
                        println!(
                            "  shrunk {}: {} -> {} forced step(s) [{}]: {}",
                            s.finding,
                            s.original_forced,
                            s.shrunk_forced,
                            s.minimality,
                            s.forced.join(" ")
                        );
                    }
                    if let Some(p) = &r.replay_saved {
                        println!("  replay bundle: {p}");
                    }
                    if let Some(p) = &r.frontier_saved {
                        println!("  frontier saved: {p}");
                    }
                }
                return Ok(r.exit_code);
            }
            let h = home(&cli.home)?;
            require_runtime(&h, json)?;
            let quiet = progress_quiet(json);
            apply_answers(&h, &path, &answers)?;
            if let Some(dest) = &save_declarations {
                let files = geo_host::infer::export(&h, &path, declarations.as_deref(), dest)?;
                for f in &files {
                    eprintln!("saved {}", f.display());
                }
            }
            let strategy = strategy.map(|x| geo_host::adapter_run::parse_strategy(&x)).transpose()?;
            let mut opts = geo_host::explore::ExploreOptions::new(Duration::from_secs(budget));
            opts.agent = agent;
            opts.declarations = declarations;
            opts.strategy = strategy;
            opts.seed = seed;
            opts.depth = depth;
            opts.trials = trials;
            opts.random_trials = random_trials;
            opts.scenario = scenario;
            let r = geo_host::explore::explore(&h, &path, &opts, &|l| {
                if !quiet {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("campaign {}", r["campaign"].as_str().unwrap_or(""));
                if r["onboarding"]["active"] == true {
                    // Zero-configuration onboarding: what was inferred (nothing was written to the project).
                    print_onboarding(&r["onboarding"]);
                    println!();
                }
                println!(
                    "{} trials; test-only: {}",
                    r["trials"].as_array().map_or(0, |t| t.len()),
                    if r["safe_test"]["claim"] == true { "yes" } else { "no" }
                );
                let trials = r["trials"].as_array().cloned().unwrap_or_default();
                for f in r["findings"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "FINDING {} [{}] {}: {}",
                        f["rule"].as_str().unwrap_or(""),
                        f["intent"].as_str().unwrap_or(""),
                        f["trial"].as_str().unwrap_or(""),
                        f["detail"].as_str().unwrap_or(""),
                    );
                    // The attempt sequence and the provider's own record of effects.
                    if let Some(t) = trials.iter().find(|t| t["id"] == f["trial"]) {
                        for s in t["trace"]["steps"].as_array().cloned().unwrap_or_default() {
                            if s["phase"] != "dispatched" || s["op"].as_str().is_some_and(|o| !o.contains(".mcp.")) {
                                println!(
                                    "    {} {}{}",
                                    s["op"].as_str().unwrap_or(""),
                                    s["phase"].as_str().unwrap_or(""),
                                    if s["geometer"] == true { " (Geometer)" } else { "" }
                                );
                            }
                        }
                        for e in t["trace"]["effects"].as_array().cloned().unwrap_or_default() {
                            println!(
                                "    effect {} {} {} intent {}",
                                e["id"].as_str().unwrap_or(""),
                                e["status"].as_str().unwrap_or(""),
                                e["strength"].as_str().unwrap_or(""),
                                e["intent"].as_str().unwrap_or("-")
                            );
                        }
                    }
                    println!("  replay: geo replay {}", f["id"].as_str().unwrap_or(""));
                }
                for p in r["parity"].as_array().cloned().unwrap_or_default() {
                    let gap = p["reached_but_not_discovered"].as_array().is_some_and(|x| !x.is_empty());
                    if gap {
                        println!(
                            "DISCOVERY GAP {}: reached {} not found statically",
                            p["agent"].as_str().unwrap_or(""),
                            p["reached_but_not_discovered"]
                        );
                    }
                }
                let nx = r["coverage"]["rules_not_exercised"].as_array().cloned().unwrap_or_default();
                if !nx.is_empty() {
                    println!("not exercised: {}", nx.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
                }
            }
            // Findings of approved rules fail the command; candidates do not.
            let approved = r["findings"].as_array().is_some_and(|f| f.iter().any(|x| x["intent"] != "candidate_rule"));
            Ok(if approved { 1 } else { 0 })
        }
        Cmd::Rules {
            cmd:
                RulesCmd::Propose {
                    path,
                    json,
                    model,
                    model_script,
                    model_endpoint,
                    allow_remote_endpoint,
                    allow_hosted_model,
                    model_api_key_env,
                    model_ca,
                    model_connect_to,
                    model_gateway_url,
                    max_cost_usd_micros,
                    max_total_tokens,
                    seed,
                    max_prompt_tokens,
                    max_output_tokens,
                    model_timeout,
                },
        } => {
            let h = home(&cli.home)?;
            let root = path.canonicalize().with_context(|| format!("{}", path.display()))?;
            let p = match model {
                Some(backend) => {
                    let script = match &model_script {
                        Some(f) => Some(std::fs::read_to_string(f).with_context(|| f.display().to_string())?),
                        None => None,
                    };
                    let opts = geo_host::rules::ModelOptions {
                        backend,
                        script,
                        endpoint: model_endpoint,
                        allow_remote_endpoint,
                        budget: geo_host::rules::ModelBudget {
                            max_prompt_tokens,
                            max_output_tokens,
                            timeout_ms: model_timeout * 1000,
                            max_cost_usd_micros,
                            max_total_tokens,
                        },
                        seed,
                        hosted: hosted_options(
                            allow_hosted_model,
                            model_api_key_env,
                            model_ca,
                            model_connect_to,
                            model_gateway_url,
                        ),
                    };
                    geo_host::rules::propose_project_model(&h, &root, &opts)?
                }
                None => {
                    // No --model: the `proposals` setting (or GEO_MODEL), when one is chosen and usable.
                    // With no model chosen (the default) nothing calls a model, exactly as before.
                    let ctx = geo_host::app::model::ModelCtx::from_process(&h.dir);
                    let chosen =
                        geo_host::model_setting::resolve_env(&h.dir, geo_host::model_setting::Scope::Proposals)?;
                    let stored = geo_host::rules::propose_project_in(&h, &root)?;
                    // A stored answer that is still current is replayed, never asked again; `--model`
                    // forces a new call.
                    if chosen.choice == geo_host::model_setting::Choice::None
                        || stored.model.as_ref().is_some_and(|m| m["stale"] != true)
                    {
                        stored
                    } else {
                        match geo_host::app::model::prepare(&ctx, geo_host::model_setting::Scope::Proposals) {
                            Ok(prep) => {
                                if !json {
                                    eprintln!(
                                        "geo: using your model setting for suggestions: {}",
                                        prep.choice.summary()
                                    );
                                }
                                let opts = geo_host::rules::ModelOptions {
                                    backend: prep.spec.clone(),
                                    script: None,
                                    endpoint: prep.endpoint.clone(),
                                    allow_remote_endpoint: false,
                                    budget: prep.limit.apply(geo_host::rules::ModelBudget {
                                        max_prompt_tokens,
                                        max_output_tokens,
                                        timeout_ms: model_timeout * 1000,
                                        max_cost_usd_micros,
                                        max_total_tokens,
                                    }),
                                    seed,
                                    hosted: {
                                        let mut h = hosted_options(
                                            allow_hosted_model,
                                            model_api_key_env,
                                            model_ca,
                                            model_connect_to,
                                            model_gateway_url,
                                        );
                                        h.gateway_url = h.gateway_url.or(prep.hosted.gateway_url.clone());
                                        h
                                    },
                                };
                                geo_host::rules::propose_project_model(&h, &root, &opts)?
                            }
                            Err(why) => {
                                eprintln!("geo: your model setting was not used: {why:#}");
                                geo_host::rules::propose_project_in(&h, &root)?
                            }
                        }
                    }
                }
            };
            let r = geo_host::rules::report(Some(&h), &root, &p)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
                return Ok(0);
            }
            let n = &r["counts"];
            println!(
                "{} candidate rules ({} with a store-enforced source), {} rejected proposals, {} declared rules ({} invalid)",
                n["candidates"], n["store_enforced"], n["rejections"], n["declared"], n["declared_invalid"]
            );
            let s = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
            if let Some(m) = r["model"].as_object() {
                println!(
                    "model {}/{} ({}{}): {} model-only candidates, {} rejected model proposals; {} prompt tokens, {} output tokens, {} ms, cost {}",
                    s(&m["backend"]),
                    s(&m["model"]),
                    s(&m["outcome"]),
                    if m["replayed"] == true { ", replayed from the store" } else { "" },
                    m["model_only_candidates"].as_array().map_or(0, Vec::len),
                    m["rejections"],
                    m["usage"]["prompt_tokens"],
                    m["usage"]["output_tokens"],
                    m["usage"]["wall_ms"],
                    if m["usage"]["cost_unknown"] == true {
                        "unknown (billed by your provider)".to_string()
                    } else {
                        format!("{} micro-USD", m["usage"]["cost_usd_micros"].as_u64().unwrap_or(0))
                    },
                );
            }
            for c in r["candidates"].as_array().cloned().unwrap_or_default() {
                println!("CANDIDATE {} [{}] {}", s(&c["id"]), s(&c["activation"]), s(&c["rule"]));
                for u in c["unless"].as_array().cloned().unwrap_or_default() {
                    println!("    unless {} = {}", s(&u["column"]), u["equals"]);
                }
                for src in c["sources"].as_array().cloned().unwrap_or_default() {
                    let at = match src["span"]["line"].as_u64() {
                        Some(l) => format!("{}:{l}", s(&src["span"]["path"])),
                        None => s(&src["span"]["path"]),
                    };
                    let enforced =
                        src["enforced_by"].as_str().map(|e| format!(", enforced by {e}")).unwrap_or_default();
                    println!(
                        "    {at} {} ({}{enforced}): {}",
                        s(&src["analyzer"]),
                        s(&src["basis"]),
                        s(&src["excerpt"])
                    );
                }
                let modes: Vec<String> = c["bindings"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|b| format!("{} {}", s(&b["mode"]), s(&b["support"])))
                    .collect();
                println!("    {}", modes.join("; "));
                if let Some(b) = c["baseline"].as_object() {
                    let v = b["verdict"].as_str().unwrap_or("");
                    let v = if v == "satisfied_on_observed_execution" { "satisfied" } else { v };
                    println!(
                        "    seed state: {v}{}",
                        b["detail"].as_str().map(|d| format!(" ({d})")).unwrap_or_default()
                    );
                }
                let covered: Vec<String> =
                    c["covered_by_declared"].as_array().cloned().unwrap_or_default().iter().map(s).collect();
                if !covered.is_empty() {
                    println!("    covered by declared {} (not run separately by geo explore)", covered.join(", "));
                }
                if c["rejected_in_review"] == true {
                    println!("    rejected in review (not run by geo explore)");
                }
            }
            for x in r["rejections"].as_array().cloned().unwrap_or_default() {
                let at = match x["source"]["span"]["line"].as_u64() {
                    Some(l) => format!("{}:{l}", s(&x["source"]["span"]["path"])),
                    None => s(&x["source"]["span"]["path"]),
                };
                println!("REJECTED {} {}: {} ({at})", s(&x["class"]), s(&x["subject"]), s(&x["detail"]));
            }
            for d in r["declared"].as_array().cloned().unwrap_or_default() {
                if d["valid"] == false {
                    println!(
                        "DECLARED {} invalid ({}): {}",
                        s(&d["id"]),
                        s(&d["problem"]["class"]),
                        s(&d["problem"]["detail"])
                    );
                }
            }
            for note in r["notes"].as_array().cloned().unwrap_or_default() {
                println!("note: {}", s(&note));
            }
            Ok(0)
        }
        Cmd::Rules { cmd: RulesCmd::Review { id, path, accept, reject, enable_ci, note, reviewer, json } } => {
            let decision = match (accept, reject, enable_ci) {
                (true, false, false) => geo_host::rules::Decision::Accept,
                (false, true, false) => geo_host::rules::Decision::Reject,
                (false, false, true) => geo_host::rules::Decision::EnableCi,
                _ => anyhow::bail!("give exactly one of --accept, --reject or --enable-ci"),
            };
            let h = home(&cli.home)?;
            let root = path.canonicalize().with_context(|| format!("{}", path.display()))?;
            // Persisted model proposals are reviewable too (no model call).
            let p = geo_host::rules::propose_project_in(&h, &root)?;
            let reviewer = reviewer.unwrap_or_else(geo_host::rules::default_reviewer);
            let r = geo_host::rules::review(&h, &p, &id, decision, &reviewer, &note)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "{} ({}): {} -> {}{}",
                    r["rule"].as_str().unwrap_or(""),
                    r["meaning"].as_str().unwrap_or(""),
                    r["from"].as_str().unwrap_or(""),
                    r["to"].as_str().unwrap_or(""),
                    if r["gates_ci"] == true { "; its findings now fail geo explore" } else { "" }
                );
            }
            Ok(0)
        }
        Cmd::Guard { cmd } => run_guard(&cli.home, cmd),
        Cmd::Decisions { cmd } => run_decisions(&cli.home, cmd),
        // R16: Prove.
        Cmd::Prove { cmd } => run_prove(&cli.home, cmd),
        Cmd::Assessment { cmd } => assessment::run(&cli.home, cmd),
        Cmd::Certificate { cmd } => certificate::run(&cli.home, cmd),
        Cmd::Charter { cmd } => charter::run_charter(cmd),
        Cmd::Lease { cmd } => primitives::run_lease(cmd),
        Cmd::Kernel { cmd } => primitives::run_kernel(cmd),
        Cmd::CheckLevel { file, proof, json } => charter::run_check_level(&file, proof.as_deref(), json),
        Cmd::Report { file, proof, out } => charter::run_report(&file, proof.as_deref(), &out),
        Cmd::Explain { path, out, charter, json } => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            charter::run_explain(&path, &home_dir, out.as_deref(), charter.as_deref(), json)
        }
        Cmd::Bench(BenchArgs {
            charter,
            candidates,
            models,
            cases,
            baseline,
            baseline_cmd,
            allow_hosted_model,
            allow_live_providers,
            dry_run,
            max_cost_usd_micros,
            out,
            json,
        }) => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            if !models.is_empty() {
                let loaded = geo_charter::read_charter_file_unchecked(&charter)
                    .with_context(|| format!("failed to load charter '{}'", charter.display()))?;
                geo_charter::validate_charter(&loaded).map_err(|e| anyhow::anyhow!("{e}"))?;
                demo::run_live_models_bench(
                    &loaded,
                    &models,
                    &home_dir,
                    allow_hosted_model || allow_live_providers,
                    dry_run,
                    max_cost_usd_micros,
                    cases.as_deref(),
                    baseline.as_deref(),
                    baseline_cmd.as_deref(),
                    out.as_deref(),
                    json,
                )
            } else if let Some(spec_path) = candidates {
                charter::run_bench_with_options(
                    &charter,
                    &spec_path,
                    out.as_deref(),
                    json,
                    Some(&home_dir),
                    allow_live_providers || allow_hosted_model,
                    dry_run,
                    cases.as_deref(),
                    baseline.as_deref(),
                    baseline_cmd.as_deref(),
                )
            } else {
                anyhow::bail!(
                    "pass either `--candidates <SPEC>` or one or more `--model <SPEC>` flags (for example `--model openrouter:meta-llama/llama-3.3-70b-instruct --allow-hosted-model`, optionally with `--baseline-cmd <COMMAND>`)"
                );
            }
        }
        Cmd::Demo { pack, out, json } => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            demo::run_demo(&pack, out.as_deref(), &home_dir, json)
        }
        Cmd::Studio { cmd: Some(StudioCmd::ExportRuntime { project, out, json }), .. } => {
            studio::run_export_runtime(&project, &out, json)
        }
        Cmd::Studio { cmd: None, path, charter, port, no_open } => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            let project_dir = path.canonicalize().unwrap_or(path);
            studio::run_studio(project_dir, home_dir, charter, port, no_open)
        }
        Cmd::Review { cmd } => charter::run_review(cmd),
        Cmd::Improve { cmd } => charter::run_improve(cmd),
        Cmd::Assurance { cmd } => assurance::run_assurance(cmd),
        Cmd::Challenge { cmd } => challenge::run_challenge(cmd),
        Cmd::Skill { reference, list_refs, json } => skill::run_skill(reference.as_deref(), list_refs, json),
        Cmd::Map(args) => map::run_map(args),
        Cmd::Effects(args) => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            effects::run_effects(args, &home_dir)
        }
        Cmd::Replay { adapter: Some(cmd), adapter_args, bundle, json, .. } => {
            let bundle = bundle.context("`geo replay --adapter` requires `--bundle <path>`")?;
            let opts = geo_host::adapter_run::AdapterReplayOptions {
                command: cmd,
                args: adapter_args,
                bundle,
                rules: vec![],
            };
            let r = geo_host::adapter_run::replay_adapter(&opts)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "replay {}: {} (rule {}, end {}, schedule: {})",
                    r.bundle,
                    if r.reproduced { "reproduced" } else if r.divergence.is_some() { "diverged" } else { "not reproduced" },
                    r.rule,
                    r.end,
                    r.schedule.join(" ")
                );
                if let Some(d) = &r.divergence {
                    println!("  divergence: {d}");
                }
                if !r.detail.is_empty() {
                    println!("  detail: {}", r.detail);
                }
            }
            Ok(r.exit_code)
        }
        Cmd::Replay { finding, clean_worker: true, json, adapter: None, .. } => {
            let finding = finding.context("`geo replay` requires a PROBLEM id (or `--adapter <cmd> --bundle <path>`)")?;
            let h = home(&cli.home)?;
            let r = geo_host::replay::replay_clean_worker(&h, &finding, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "{}: {} on a clean worker (criterion {} {}){}",
                    finding,
                    r["state"].as_str().unwrap_or(""),
                    r["criterion"].as_str().unwrap_or(""),
                    if r["criterion_met"] == true { "met" } else { "not met" },
                    r["divergence"].as_str().map(|d| format!("; first divergence: {d}")).unwrap_or_default()
                );
                for c in r["changed"].as_array().cloned().unwrap_or_default() {
                    println!("  changed: {}", c.as_str().unwrap_or(""));
                }
                for x in r["reasons"].as_array().cloned().unwrap_or_default() {
                    println!("  {}", x.as_str().unwrap_or(""));
                }
            }
            Ok(if r["criterion_met"] == true {
                0
            } else if r["state"] == "incompatible" {
                2
            } else {
                3
            })
        }
        Cmd::Shrink { finding, budget, confirm, json } => {
            let h = home(&cli.home)?;
            let opts = geo_host::replay::ShrinkOptions { budget, confirm, ..Default::default() };
            let r = geo_host::replay::shrink_with(&h, &finding, &opts, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else if let Some(e) = r["error"].as_str() {
                println!("{finding}: not shrunk: {e}");
            } else {
                println!(
                    "{finding}: {} -> {} node(s), {} -> {} forced decision(s); {} ({} runs); {}",
                    r["original"]["nodes"],
                    r["result"]["nodes"],
                    r["original"]["forced"],
                    r["result"]["forced"],
                    r["minimality"].as_str().unwrap_or(""),
                    r["runs"],
                    if r["accepted"] == true {
                        "confirmed by replays from fresh resets".to_string()
                    } else {
                        format!("NOT accepted: {}", r["flaky"].as_str().unwrap_or("flaky"))
                    }
                );
                println!("  witness: forced {}", r["witness"]["forced"]);
                println!("  {}", r["minimality_basis"].as_str().unwrap_or(""));
            }
            Ok(if r["accepted"] == true { 0 } else { 2 })
        }
        Cmd::Verify { finding, path, json } => {
            let h = home(&cli.home)?;
            let r = geo_host::replay::verify(&h, &finding, path.as_deref(), &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                let fv = &r["fix_verification"];
                println!(
                    "{finding} on {}: {} ({} run(s), {} exercising, {} violating)",
                    r["path"].as_str().unwrap_or(""),
                    r["verdict"].as_str().unwrap_or(""),
                    fv["runs"],
                    fv["exercised"],
                    fv["violated"]
                );
                for u in fv["unmet"].as_array().cloned().unwrap_or_default() {
                    println!("  unmet: {}", u.as_str().unwrap_or(""));
                }
                for x in fv["reasons"].as_array().cloned().unwrap_or_default() {
                    println!("  {}", x.as_str().unwrap_or(""));
                }
            }
            Ok(match r["verdict"].as_str() {
                Some("no_longer_reproduced") => 0,
                Some("reproduced") => 1,
                _ => 2,
            })
        }
        Cmd::ModelUpgrade(args) => {
            let ModelUpgradeArgs {
                path,
                declarations,
                from,
                from_script,
                baseline_samples,
                estimate,
                to,
                model_script,
                model_endpoint,
                allow_remote_endpoint,
                allow_hosted_model,
                model_api_key_env,
                model_ca,
                model_connect_to,
                model_gateway_url,
                max_cost_usd_micros,
                scenarios,
                samples,
                seed,
                max_turns,
                max_calls,
                max_prompt_tokens,
                max_output_tokens,
                max_total_tokens,
                time_budget,
                json,
            } = *args;
            let h = home(&cli.home)?;
            // No --to: the model of the `check` setting (Model settings / `geo model use`); --to wins.
            let ctx = geo_host::app::model::ModelCtx::from_process(&h.dir);
            let mut setting_server = None;
            let mut setting_limit = geo_host::model_setting::Limit::default();
            let (to, model_endpoint) = match to {
                Some(t) => (t, model_endpoint),
                None => {
                    let p = geo_host::app::model::prepare(&ctx, geo_host::model_setting::Scope::Check)
                        .context("--to is not given and the `check` model setting cannot be used (see `geo model`)")?;
                    if !progress_quiet(json) {
                        eprintln!("geo: using your model setting for checks: {}", p.choice.summary());
                    }
                    let e = model_endpoint.or_else(|| p.endpoint.clone());
                    let spec = p.spec.clone();
                    setting_limit = p.limit.clone();
                    setting_server = Some(p);
                    (spec, e)
                }
            };
            // The spend limit of the setting applies unless the flags say otherwise.
            let max_total_tokens = max_total_tokens.or(setting_limit.tokens);
            let max_cost_usd_micros =
                if max_cost_usd_micros == 0 { setting_limit.usd_micros.unwrap_or(0) } else { max_cost_usd_micros };
            let mut o = geo_host::upgrade::UpgradeOptions::new(path, &to);
            o.from = if from == "simulated" { "stand-in".to_string() } else { from };
            o.from_script = from_script
                .as_ref()
                .map(|p| std::fs::read_to_string(p).with_context(|| format!("{}", p.display())))
                .transpose()?;
            o.baseline_samples = baseline_samples;
            o.hosted =
                hosted_options(allow_hosted_model, model_api_key_env, model_ca, model_connect_to, model_gateway_url);
            o.declarations = declarations;
            o.script = model_script
                .as_ref()
                .map(|p| std::fs::read_to_string(p).with_context(|| format!("{}", p.display())))
                .transpose()?;
            o.endpoint = model_endpoint;
            o.allow_remote_endpoint = allow_remote_endpoint;
            o.scenarios = scenarios;
            o.samples = samples;
            o.seed = seed;
            o.max_turns = max_turns;
            o.budget = geo_host::upgrade::UpgradeBudget {
                calls: max_calls.unwrap_or(12),
                calls_explicit: max_calls.is_some(),
                prompt_tokens_per_call: max_prompt_tokens,
                output_tokens_per_call: max_output_tokens,
                total_tokens: max_total_tokens.unwrap_or(40_000),
                wall_secs: time_budget,
                cost_usd_micros: max_cost_usd_micros,
                tokens_explicit: max_total_tokens.is_some(),
            };
            if estimate {
                let e = geo_host::upgrade::estimate(&h, &o)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&e)?);
                } else {
                    print_estimate(&e);
                }
                return Ok(0);
            }
            let r = geo_host::upgrade::model_upgrade(&h, &o, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print_model_upgrade(&r);
            }
            drop(setting_server);
            let sum = &r["fresh_calls"]["summary"];
            Ok(if sum["changed_rule_violated"].as_u64().unwrap_or(0) > 0 {
                1
            } else if sum["unknown"].as_u64().unwrap_or(0)
                + sum["not_run"].as_u64().unwrap_or(0)
                + sum["baseline_varies"].as_u64().unwrap_or(0)
                > 0
            {
                2
            } else {
                0
            })
        }
        Cmd::Stability(args) => {
            let StabilityArgs {
                path,
                declarations,
                plan,
                model,
                model_script,
                candidate,
                candidate_script,
                variations,
                long_messages,
                model_endpoint,
                allow_remote_endpoint,
                allow_hosted_model,
                model_api_key_env,
                model_ca,
                model_connect_to,
                model_gateway_url,
                max_cost_usd_micros,
                scenarios,
                samples,
                seed,
                max_turns,
                max_calls,
                max_prompt_tokens,
                max_output_tokens,
                max_total_tokens,
                time_budget,
                json,
            } = *args;
            let h = home(&cli.home)?;
            // No --model: the model of the `check` setting, as for a model-change check.
            let ctx = geo_host::app::model::ModelCtx::from_process(&h.dir);
            let mut setting_server = None;
            let mut setting_limit = geo_host::model_setting::Limit::default();
            let (model, model_endpoint) = match model {
                Some(m) => (m, model_endpoint),
                None => {
                    let p = geo_host::app::model::prepare(&ctx, geo_host::model_setting::Scope::Check).context(
                        "--model is not given and the `check` model setting cannot be used (see `geo model`)",
                    )?;
                    if !progress_quiet(json) {
                        eprintln!("geo: using your model setting for checks: {}", p.choice.summary());
                    }
                    let e = model_endpoint.or_else(|| p.endpoint.clone());
                    let spec = p.spec.clone();
                    setting_limit = p.limit.clone();
                    setting_server = Some(p);
                    (spec, e)
                }
            };
            let max_total_tokens = max_total_tokens.or(setting_limit.tokens);
            let max_cost_usd_micros =
                if max_cost_usd_micros == 0 { setting_limit.usd_micros.unwrap_or(0) } else { max_cost_usd_micros };
            let read = |p: &Option<PathBuf>| -> Result<Option<String>> {
                p.as_ref().map(|p| std::fs::read_to_string(p).with_context(|| format!("{}", p.display()))).transpose()
            };
            let mut o = geo_host::stability::StabilityOptions::new(path, &model);
            o.declarations = declarations;
            o.script = read(&model_script)?;
            o.candidate = candidate;
            o.candidate_script = read(&candidate_script)?;
            o.variations = variations
                .iter()
                .map(|v| geo_host::stability::kind_of(v).with_context(|| format!("--variation {v}: unknown variation")))
                .collect::<Result<_>>()?;
            o.long_messages = long_messages;
            o.endpoint = model_endpoint;
            o.allow_remote_endpoint = allow_remote_endpoint;
            o.hosted =
                hosted_options(allow_hosted_model, model_api_key_env, model_ca, model_connect_to, model_gateway_url);
            o.scenarios = scenarios;
            o.samples = samples;
            o.seed = seed;
            o.max_turns = max_turns;
            o.budget = geo_host::upgrade::UpgradeBudget {
                calls: max_calls.unwrap_or(12),
                calls_explicit: max_calls.is_some(),
                prompt_tokens_per_call: max_prompt_tokens,
                output_tokens_per_call: max_output_tokens,
                total_tokens: max_total_tokens.unwrap_or(60_000),
                wall_secs: time_budget,
                cost_usd_micros: max_cost_usd_micros,
                tokens_explicit: max_total_tokens.is_some(),
            };
            if plan {
                let p = geo_host::stability::plan(&h, &o)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&p)?);
                } else {
                    print_stability_plan(&p);
                }
                return Ok(0);
            }
            let r = geo_host::stability::check(&h, &o, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print_stability(&r);
            }
            drop(setting_server);
            Ok(geo_host::app::outcome::stability_exit(&r))
        }
        Cmd::Model { cmd, json } => {
            let dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            model_command(&dir, cmd.unwrap_or(ModelCmd::Status { json }), json)
        }
        Cmd::Regression { cmd: RegressionCmd::Keep { finding, allow, json } } => {
            let h = home(&cli.home)?;
            let allow = allow
                .iter()
                .map(|a| {
                    let (n, o) =
                        a.split_once('=').with_context(|| format!("--allow {a}: expected <node>=<outcome>"))?;
                    let o = Expectation::parse(o).with_context(|| format!("--allow {a}: unknown outcome {o}"))?;
                    Ok((n.to_string(), o))
                })
                .collect::<Result<Vec<_>>>()?;
            let opts = geo_host::replay::KeepOptions { allow };
            person_must_confirm(&keep_lines(&h, &finding, &opts)?, "Keep it?")?;
            let r = geo_host::replay::keep_regression_with(&h, &finding, &opts, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "kept {} ({}): {}; neighbourhood {}; file {}{}",
                    r["regression"].as_str().unwrap_or(""),
                    r["rule"].as_str().unwrap_or(""),
                    r["scope"].as_str().unwrap_or(""),
                    r["neighborhood"],
                    r["file"].as_str().unwrap_or(""),
                    if r["already_kept"] == true { " (already kept)" } else { "" }
                );
                println!("{}", geo_host::ci_snippet::kept_hint());
            }
            Ok(0)
        }
        Cmd::Regression { cmd: RegressionCmd::List { path, declarations, json } } => {
            let h = home(&cli.home)?;
            let r = geo_host::replay::regressions_in(&h, &path, declarations.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                for x in r["regressions"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "{} {} (finding {}): last {}; {}",
                        x["regression"].as_str().unwrap_or(""),
                        x["rule"].as_str().unwrap_or(""),
                        x["finding"].as_str().unwrap_or("-"),
                        x["last_verdict"].as_str().unwrap_or("not run"),
                        x["file"].as_str().unwrap_or("store only")
                    );
                }
            }
            Ok(0)
        }
        Cmd::Regression { cmd: RegressionCmd::Run { path, declarations, json } } => {
            let h = home(&cli.home)?;
            let r = geo_host::replay::run_regressions(&h, &path, declarations.as_deref(), &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                for x in r["results"].as_array().cloned().unwrap_or_default() {
                    println!("{}: {}", x["regression"].as_str().unwrap_or(""), x["verdict"].as_str().unwrap_or(""));
                }
            }
            let results = r["results"].as_array().cloned().unwrap_or_default();
            Ok(if results.iter().any(|x| x["verdict"] == "reproduced") {
                1
            } else if results.iter().all(|x| x["verdict"] == "no_longer_reproduced") {
                0
            } else {
                2
            })
        }
        Cmd::Replay { finding, clean_worker: false, json, adapter: None, .. } => {
            let finding = finding.context("`geo replay` requires a PROBLEM id (or `--adapter <cmd> --bundle <path>`)")?;
            let h = home(&cli.home)?;
            let r = geo_host::explore::replay(&h, &finding, &|l| {
                if !progress_quiet(json) {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!(
                    "{}: {} ({}); {}",
                    r["finding"].as_str().unwrap_or(""),
                    r["reproduction"].as_str().unwrap_or(""),
                    r["verdict"].as_str().unwrap_or(""),
                    r["detail"].as_str().unwrap_or("")
                );
            }
            Ok(if r["reproduction"] == "property_reproduced" { 0 } else { 3 })
        }
        Cmd::Mcp { cmd: McpCmd::Serve { allow_adapter } } => {
            mcp::serve(cli.home.clone().unwrap_or_else(Home::default_dir), allow_adapter)
        }
        Cmd::Mcp { cmd: McpCmd::Install { client: None, .. } } => {
            anyhow::bail!(
                "Geometer needs to know which assistant to add itself to. Run `geo mcp install --client claude-code`, or use `--client cursor`."
            )
        }
        Cmd::Mcp { cmd: McpCmd::Install { client: Some(client), write, yes, config } } => {
            mcp::install(client, write, yes, config, cli.home.as_deref())
        }
        Cmd::Mcp { cmd: McpCmd::Wrap { config, write, yes, pack, json } } => {
            mcp_wrap::wrap(config, write, yes, pack, json, cli.home.as_deref())
        }
        Cmd::Mcp { cmd: McpCmd::Unwrap { config, write, yes } } => mcp_wrap::unwrap(config, write, yes),
        Cmd::Mcp { cmd: McpCmd::Mode { words, all, config } } => {
            mcp_wrap::mode(words, all, config, cli.home.clone().unwrap_or_else(Home::default_dir))
        }
        Cmd::Mcp { cmd: McpCmd::Try { words, pack, scenario, fault, tool, length, record_model, command } } => {
            let mut w = words.into_iter();
            let (action, id) = (w.next(), w.next());
            mcp_try::dispatch(
                cli.home.clone().unwrap_or_else(Home::default_dir),
                action,
                id,
                mcp_try::Args { pack, scenario, fault, tool, length, record_model, command },
            )
        }
        Cmd::Mcp { cmd: McpCmd::Record { server, all, length, yes, list, delete, http, listen } } => {
            mcp_record::record(
                cli.home.clone().unwrap_or_else(Home::default_dir),
                mcp_record::RecordArgs { server, all, length, yes, list, delete, http, listen },
            )
        }
        Cmd::Mcp { cmd: McpCmd::Twin { recordings, name, list } } => {
            mcp_record::twin(cli.home.clone().unwrap_or_else(Home::default_dir), recordings, name, list)
        }
        Cmd::Mcp { cmd: McpCmd::Tools { server } } => {
            mcp_wrap::tools(&cli.home.clone().unwrap_or_else(Home::default_dir), server.as_deref())
        }
        Cmd::Mcp { cmd: McpCmd::Proxy { name, project, pack, url, command } } => {
            mcp_wrap::proxy(cli.home.clone().unwrap_or_else(Home::default_dir), name, project, pack, url, command)
        }
        Cmd::Ci { snippet: Some(_), .. } => {
            print!("{}", geo_host::ci_snippet::GITHUB_ACTIONS);
            Ok(0)
        }
        Cmd::Ci {
            path,
            json,
            report,
            junit,
            budget,
            declarations,
            require_exercised,
            assessment,
            snippet: None,
            pack,
            adapter_explore,
            strategy,
            trials,
            depth,
            seed,
        } => {
            if let Some(opts) = adapter_explore.into_options(strategy.as_deref(), trials, depth, seed)? {
                let quiet = progress_quiet(json);
                let ci = geo_host::adapter_run::ci_adapter(&opts, &|l| {
                    if !quiet {
                        eprintln!("{l}");
                    }
                });
                if let Some(p) = &report {
                    std::fs::write(p, serde_json::to_vec_pretty(&ci.json)?)?;
                }
                if let Some(p) = &junit {
                    std::fs::write(p, &ci.junit)?;
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&ci.json)?);
                } else {
                    println!(
                        "adapter {} ({}): {} ({} trial(s), {} finding(s))",
                        ci.report.adapter,
                        ci.report.strategy,
                        ci.report.outcome,
                        ci.report.trials_run,
                        ci.report.findings.len()
                    );
                    for f in &ci.report.findings {
                        println!(
                            "{} {} {}: {}",
                            if f.gating { "PROBLEM" } else { "SUGGESTED" },
                            f.rule,
                            f.trial,
                            f.detail
                        );
                    }
                }
                return Ok(ci.exit_code);
            }
            ask_for_twins(&pack)?;
            let r = run_ci(
                &cli.home,
                &path,
                json,
                report,
                junit,
                budget,
                declarations,
                require_exercised,
                assessment,
                None,
                false,
                None,
            )?;
            offer_docker_after(&r, json)?;
            let blocked = docker_offer::report_blocked_by_docker(&r.json);
            if json {
                println!("{}", serde_json::to_string_pretty(&r.json)?);
            } else {
                println!("{}", r.json["headline"].as_str().unwrap_or(""));
                for p in r.json["problems"].as_array().into_iter().flatten() {
                    println!(
                        "{} {}{}",
                        if p["gating"] == true { "PROBLEM" } else { "SUGGESTED (not gating)" },
                        p["headline"].as_str().unwrap_or(""),
                        p["replay"].as_str().map(|x| format!("  [{x}]")).unwrap_or_default()
                    );
                }
                for m in r.json["missing"].as_array().into_iter().flatten() {
                    println!("MISSING {}", m.as_str().unwrap_or(""));
                }
                for m in r.json["infrastructure"].as_array().into_iter().flatten() {
                    let m = m.as_str().unwrap_or("");
                    if geo_host::docker::is_missing_or_stopped(m) {
                        println!(
                            "COULD NOT RUN {}",
                            docker_offer::script_message(&geo_host::docker_setup::facts_from(Err(m.into())))
                        );
                    } else {
                        println!("COULD NOT RUN {m}");
                    }
                }
                let nx = r.json["approved_rules_not_exercised"].as_array().cloned().unwrap_or_default();
                if !nx.is_empty() {
                    println!("not exercised: {}", nx.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
                }
                // A run that never started has no news about what Guard does.
                if !blocked {
                    println!("kept checks: {}", r.json["kept_checks"]["note"].as_str().unwrap_or(""));
                    match r.json["autonomy_progress"]["error"].as_str() {
                        Some(e) => println!("Guard progress could not be read: {e}"),
                        None => print!("{}", status::render_progress(&r.json["autonomy_progress"])),
                    }
                }
                if let Some(a) = r.json.get("assessment") {
                    match a["error"].as_str() {
                        Some(e) => println!("ASSESSMENT NOT WRITTEN {e}"),
                        None => println!(
                            "assessment {} written to {} (open report.html)",
                            a["id"].as_str().unwrap_or(""),
                            a["dir"].as_str().unwrap_or("")
                        ),
                    }
                }
                println!("outcome {} (exit {})", r.json["outcome"].as_str().unwrap_or(""), r.exit_code);
            }
            Ok(r.exit_code)
        }
        Cmd::Check {
            path,
            json,
            budget,
            declarations,
            require_exercised,
            verbose,
            fault,
            at,
            pack,
            affected,
            affected_preview,
        } => {
            let affected_rep = if affected || affected_preview {
                let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
                Some(effects::compute_affected_preview(&home_dir, &path)?)
            } else {
                None
            };
            if affected_preview {
                let rep = affected_rep.expect("computed above");
                if json {
                    let out = serde_json::json!({
                        "mode": "affected_preview",
                        "verification_executed": false,
                        "cached_pass_fabricated": false,
                        "affected": rep,
                    });
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    print!("{}", effects::format_affected_text(&rep));
                }
                return Ok(0);
            }
            if !json
                && let Some(rep) = &affected_rep
            {
                println!("{}", effects::format_affected_text(rep));
            }
            ask_for_twins(&pack)?;
            let st = Stages::new(verbose);
            let mut r = run_ci(
                &cli.home,
                &path,
                json,
                None,
                None,
                budget,
                declarations,
                require_exercised,
                None,
                (!json && st.quiet()).then_some(&st),
                true,
                fault.zip(at),
            )?;
            if let Some(rep) = affected_rep {
                r.json["affected"] = serde_json::to_value(rep)?;
            }
            offer_docker_after(&r, json)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r.json)?);
            } else {
                if st.quiet() {
                    eprintln!("Done.\n");
                }
                print!("{}", in_domain(&cli.home, &r.json, render_check(&r.json, r.exit_code, &st, verbose)));
            }
            finish_recordings(&cli.home, &r);
            Ok(r.exit_code)
        }
        Cmd::Practice { world, check, verbose } => {
            let h = home(&cli.home)?;
            let dir = geo_host::app::practice::write_world(&h, geo_host::app::practice::world(&world)?)?;
            println!("The practice project is at {}", dir.display());
            if check {
                println!("Checking it now...\n");
                let st = Stages::new(verbose);
                let r = run_ci(
                    &cli.home,
                    &dir,
                    false,
                    None,
                    None,
                    None,
                    None,
                    false,
                    None,
                    st.quiet().then_some(&st),
                    true,
                    None,
                )?;
                offer_docker_after(&r, false)?;
                if st.quiet() {
                    eprintln!("Done.\n");
                }
                print!("{}", in_domain(&cli.home, &r.json, render_check(&r.json, r.exit_code, &st, verbose)));
                finish_recordings(&cli.home, &r);
                return Ok(r.exit_code);
            }
            println!("\nNext: geo check {}", dir.display());
            Ok(0)
        }
        Cmd::App { cmd: AppCmd::Worker { id } } => {
            let dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            Ok(geo_host::app::jobs::worker_main(&dir, &id))
        }
        Cmd::App { cmd: AppCmd::Start { path, budget } } => {
            use geo_host::app;
            let h = home(&cli.home)?;
            let root = path.canonicalize().with_context(|| format!("{}", path.display()))?;
            // No Docker, or one that is too old, is refused in words before a check is recorded.
            geo_host::docker::preflight().map_err(|m| anyhow::anyhow!(m))?;
            let p = app::open_project(&h, &root, None)?;
            let options = app::jobs::CheckOptions { budget_secs: budget, ..Default::default() };
            let c = app::start_check(
                &h,
                &app::jobs::Launcher::geo_cli()?,
                &p.id,
                app::CheckRequest { kind: None, options },
            )?;
            println!("{}", serde_json::to_string_pretty(&app::check(&h, &c.id)?)?);
            Ok(0)
        }
        Cmd::App { cmd: AppCmd::Show { id } } => {
            let h = home(&cli.home)?;
            println!("{}", serde_json::to_string_pretty(&geo_host::app::check(&h, &id)?)?);
            Ok(0)
        }
        Cmd::App { cmd: AppCmd::Stop { id } } => {
            let h = home(&cli.home)?;
            println!("{}", serde_json::to_string_pretty(&geo_host::app::stop_check(&h, &id)?)?);
            Ok(0)
        }
        Cmd::App { cmd: AppCmd::Snapshot } => {
            use geo_host::app;
            let h = home(&cli.home)?;
            app::jobs::reconcile_all(&h);
            let mut projects = vec![];
            for p in app::projects(&h)? {
                let problems: Vec<_> = app::problems(&h, &p.id)?
                    .iter()
                    .filter_map(|x| x["id"].as_str().and_then(|id| app::problem(&h, id).ok()))
                    .collect();
                projects.push(serde_json::json!({
                    "id": p.id, "root": p.root,
                    "checks": app::checks(&h, Some(&p.id))?,
                    "problems": problems,
                    "kept": app::regressions(&h, &p.id)?["kept"],
                }));
            }
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"projects": projects}))?);
            Ok(0)
        }
        Cmd::App { cmd: AppCmd::ExampleAdapter { mode, extra } } => {
            example_adapter::run_stdio(&mode, extra)
        }
        Cmd::Run { path, json, timeout, install_timeout, targets, observe } => {
            let h = home(&cli.home)?;
            require_runtime(&h, json)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let c2 = cancel.clone();
            ctrlc::set_handler(move || {
                if c2.swap(true, Ordering::SeqCst) {
                    // Second interrupt: exit immediately; sandboxes carry owner labels for `geo gc`.
                    std::process::exit(130);
                }
                eprintln!("geo: cancelling; stopping sandboxes...");
            })?;
            let opts = run::RunOptions {
                test_timeout: Duration::from_secs(timeout),
                install_timeout: Duration::from_secs(install_timeout),
                only: targets,
                observe,
                ..Default::default()
            };
            let quiet = progress_quiet(json);
            let r = run::run_tests(&h, &path, &opts, &cancel, &|l| {
                if !quiet {
                    eprintln!("{l}");
                }
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report_json(&r))?);
            } else {
                for run in &r.runs {
                    let (p, f, s, n) = run.cases.iter().fold((0, 0, 0, 0), |a, c| match c.outcome {
                        TestOutcome::Passed => (a.0 + 1, a.1, a.2, a.3),
                        TestOutcome::Failed | TestOutcome::Errored => (a.0, a.1 + 1, a.2, a.3),
                        TestOutcome::Skipped => (a.0, a.1, a.2 + 1, a.3),
                        TestOutcome::NotRun => (a.0, a.1, a.2, a.3 + 1),
                    });
                    println!(
                        "{} {}: {} passed, {} failed, {} skipped, {} not run, exit {:?}{}",
                        run.target,
                        run.execution.as_str(),
                        p,
                        f,
                        s,
                        n,
                        run.exit_code,
                        if run.complete { "" } else { " (INCOMPLETE)" }
                    );
                    for c in
                        run.cases.iter().filter(|c| matches!(c.outcome, TestOutcome::Failed | TestOutcome::Errored))
                    {
                        println!(
                            "  FAILED {} {}",
                            c.id,
                            c.message.as_deref().unwrap_or("").lines().next().unwrap_or("")
                        );
                    }
                    for note in &run.notes {
                        println!("  note: {note}");
                    }
                }
                for (t, why) in &r.skipped {
                    println!("NOT RUN {t}: {why}");
                }
                for o in &r.observation {
                    println!(
                        "OBSERVED {}: {} statements; writes {} committed, {} aborted, {} unknown; {} commits, {} rollbacks{}",
                        o.service,
                        o.statements,
                        o.committed,
                        o.aborted,
                        o.unknown,
                        o.transactions_committed,
                        o.transactions_rolled_back,
                        if o.complete() {
                            String::new()
                        } else {
                            format!(
                                "; INCOMPLETE (dropped {}, rejected {:?}, adapter {:?})",
                                o.dropped, o.rejected, o.adapter
                            )
                        }
                    );
                }
                for gap in &r.graph.gaps {
                    println!("GAP [{}] {}: {}", gap.capability.as_str(), gap.subject, gap.reason);
                }
                println!("campaign {} recorded in {}", r.campaign, h.dir.display());
            }
            Ok(if r.cancelled {
                130
            } else if r.failed_cases() > 0
                || r.runs.iter().any(|x| x.complete && x.exit_code != Some(0) && x.cases.is_empty())
            {
                1
            } else if !r.all_complete() || !r.skipped.is_empty() || r.runs.is_empty() || !r.graph.ambiguities.is_empty()
            {
                2
            } else {
                0
            })
        }
        Cmd::Decide { path, module, subject, choice } => {
            let h = home(&cli.home)?;
            let root = path.canonicalize()?;
            run::remember_decision(&h, &root, &module, &subject, &choice)?;
            println!("remembered: {module} {subject} = {choice}");
            Ok(0)
        }
        Cmd::Shell { cmd, path, image, detach } => {
            let h = home(&cli.home)?;
            match cmd {
                None => {
                    let s = session::create(&h, &path, &session::CreateOptions { image, limits: Default::default() })?;
                    eprintln!(
                        "session {} started in sandbox {} ({}; network open for this discovery session; revision {})",
                        s.id, s.container, s.record.image, s.record.revision.digest
                    );
                    eprintln!(
                        "detach with ctrl-\\ ; re-attach with `geo shell attach {}` ; end with `geo shell stop {}`",
                        s.id, s.id
                    );
                    if detach {
                        println!("{}", s.id);
                        return Ok(0);
                    }
                    let st = session::attach_command(&s).status()?;
                    Ok(st.code().unwrap_or(0).min(1))
                }
                Some(ShellCmd::Attach { id }) => {
                    let s = session::get(&h, &id)?;
                    anyhow::ensure!(s.state == "active" && session::is_running(&s), "session {id} is not running");
                    let st = session::attach_command(&s).status()?;
                    Ok(st.code().unwrap_or(0).min(1))
                }
                Some(ShellCmd::Stop { id }) => {
                    let d = session::stop(&h, &id)?;
                    match d {
                        Some(d) => println!("stopped {id}; transcript kept as discovery evidence {d} (not a workload)"),
                        None => println!("stopped {id}; no transcript was available"),
                    }
                    Ok(0)
                }
                Some(ShellCmd::List) => {
                    for s in session::list(&h)? {
                        let live =
                            if s.state == "active" && session::is_running(&s) { "running" } else { s.state.as_str() };
                        println!("{} {} {} {}", s.id, live, s.record.image, s.root);
                    }
                    Ok(0)
                }
                Some(ShellCmd::Revision { id }) => {
                    let r = session::revision(&h, &id)?;
                    println!("{} {} (start {})", if r.changed { "CHANGED" } else { "unchanged" }, r.now, r.start);
                    Ok(if r.changed { 1 } else { 0 })
                }
                Some(ShellCmd::Exec { id, argv }) => {
                    let s = session::get(&h, &id)?;
                    let a: Vec<&str> = argv.iter().map(String::as_str).collect();
                    print!("{}", session::exec(&s, &a)?);
                    Ok(0)
                }
                Some(ShellCmd::Promote { id, manual, json }) => {
                    let p = geo_host::promote::promote(&h, &id, &manual)?;
                    let r = &p.recipe;
                    if json {
                        println!("{}", String::from_utf8(r.encode())?);
                    } else {
                        println!(
                            "{} ({} commands{}); replayable: {}",
                            r.id,
                            p.commands,
                            if p.edited { ", on the session's edited revision" } else { "" },
                            if r.replayable { "yes" } else { "no" }
                        );
                        for n in &r.graph.nodes {
                            println!("  {}", n.op.name.trim_start_matches("session:"));
                        }
                        for g in &r.gaps {
                            println!("GAP {}: {}", g.subject, g.reason);
                        }
                    }
                    Ok(if r.replayable { 0 } else { 2 })
                }
            }
        }
        Cmd::Workload { cmd } => match cmd {
            WorkloadCmd::Replay { recipe, times, json } => {
                let h = home(&cli.home)?;
                let r = geo_host::promote::replay(&h, &recipe, times)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else if let Some(why) = r["refused"].as_str() {
                    println!("{recipe}: replay refused: {why}");
                    for g in r["gaps"].as_array().into_iter().flatten() {
                        println!("GAP {}: {}", g["subject"].as_str().unwrap_or(""), g["reason"].as_str().unwrap_or(""));
                    }
                } else {
                    println!(
                        "{recipe}: {} ({})",
                        r["reproduction"].as_str().unwrap_or(""),
                        r["criterion"].as_str().unwrap_or("")
                    );
                    for run in r["runs"].as_array().into_iter().flatten() {
                        println!("  run {}: statuses {} (expected {})", run["run"], run["statuses"], r["expected"]);
                    }
                }
                Ok(match r["reproduction"].as_str() {
                    Some("workload_repeated") => 0,
                    Some("not_attempted") => 2,
                    _ => 3,
                })
            }
            WorkloadCmd::Import { path, config, declarations, json } => {
                let h = home(&cli.home)?;
                let declarations = geo_host::workload::effective_declarations(&h, &path, declarations.as_deref())?;
                let imp = geo_host::workload::import_with(&path, config.as_deref(), declarations.as_deref())?;
                let r = geo_host::workload::import_report(&path, &imp);
                if json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else {
                    for x in r["recipes"].as_array().unwrap() {
                        let nodes: Vec<String> = x["nodes"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|n| {
                                format!("{} ({})", n["op"].as_str().unwrap_or(""), n["expect"].as_str().unwrap_or("?"))
                            })
                            .collect();
                        println!(
                            "{:<44} [{}] {}",
                            x["id"].as_str().unwrap_or(""),
                            x["sources"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|s| s.as_str().unwrap_or(""))
                                .collect::<Vec<_>>()
                                .join(","),
                            nodes.join(" -> ")
                        );
                    }
                    for g in &imp.gaps {
                        println!("GAP {}: {}", g.subject, g.reason);
                    }
                    for n in &imp.notes {
                        println!("note: {n}");
                    }
                }
                Ok(if imp.recipes.is_empty() { 2 } else { 0 })
            }
            WorkloadCmd::Run { path, recipes, compose, repeat, until_contention, config, declarations, json } => {
                let h = home(&cli.home)?;
                let opts = geo_host::workload::RunOptions {
                    recipes,
                    compose: compose.iter().map(|c| c.split(',').map(|x| x.trim().to_string()).collect()).collect(),
                    repeat,
                    until_contention,
                    config,
                    declarations,
                };
                let quiet = progress_quiet(json);
                let r = geo_host::workload::run(&h, &path, &opts, &|l| {
                    if !quiet {
                        eprintln!("{l}");
                    }
                })?;
                let mut code = 0;
                for run in r["runs"].as_array().unwrap() {
                    for a in run["attempts"].as_array().unwrap() {
                        if a["nodes"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|n| !n["skipped"].is_null() || !n["error"].is_null())
                        {
                            code = code.max(2);
                        }
                        if a["findings"].as_array().unwrap().iter().any(|f| f["intent"] == "approved_rule") {
                            code = 1;
                        }
                    }
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else {
                    println!("workload run {}", r["id"].as_str().unwrap_or(""));
                    for run in r["runs"].as_array().unwrap() {
                        for a in run["attempts"].as_array().unwrap() {
                            println!(
                                "{} (attempt {}, trial {})",
                                run["recipe"].as_str().unwrap_or(""),
                                a["attempt"],
                                a["trial"].as_str().unwrap_or("")
                            );
                            for n in a["nodes"].as_array().unwrap() {
                                let o = &n["outcome"];
                                let state = if !n["skipped"].is_null() {
                                    format!("SKIPPED {}", n["skipped"].as_str().unwrap_or(""))
                                } else if !n["error"].is_null() {
                                    format!("ERROR {}", n["error"].as_str().unwrap_or(""))
                                } else {
                                    format!(
                                        "{} -> {} ({})",
                                        n["status"],
                                        o["observed"].as_str().unwrap_or("?"),
                                        o["detail"].as_str().unwrap_or("")
                                    )
                                };
                                println!(
                                    "  {:<36} {:<42} {state}",
                                    n["id"].as_str().unwrap_or(""),
                                    n["op"].as_str().unwrap_or("").chars().take(42).collect::<String>()
                                );
                            }
                            for c in a["contention"].as_array().unwrap() {
                                println!(
                                    "  CONTENTION {} {} on {} {:?} between {}",
                                    c["strength"].as_str().unwrap_or(""),
                                    c["attribution"].as_str().unwrap_or(""),
                                    c["ns"].as_str().unwrap_or(""),
                                    c["keys"],
                                    c["workflows"]
                                );
                            }
                            for f in a["findings"].as_array().unwrap() {
                                println!(
                                    "  FINDING {} [{}]: {}",
                                    f["rule"].as_str().unwrap_or(""),
                                    f["intent"].as_str().unwrap_or(""),
                                    f["detail"].as_str().unwrap_or("")
                                );
                            }
                        }
                    }
                }
                Ok(code)
            }
        },
        Cmd::Env { cmd } => {
            let h = home(&cli.home)?;
            let log = |l: &str| eprintln!("{l}");
            match cmd {
                EnvCmd::Plan { path, json, agents, declarations } => {
                    let spec = geo_host::envs::plan_with(&path, declarations.as_deref())?;
                    if agents {
                        let d = geo_env::agents::discover(&path.canonicalize()?, &spec);
                        if json {
                            println!("{}", String::from_utf8(d.encode())?);
                        } else {
                            print_agents(&path.canonicalize()?, &d);
                        }
                        return Ok(if d.gaps.is_empty() { 0 } else { 2 });
                    }
                    if json {
                        println!("{}", String::from_utf8(spec.encode())?);
                    } else {
                        print_env_plan(&spec);
                    }
                    Ok(if spec.gaps.iter().any(|g| g.needs_human) { 2 } else { 0 })
                }
                EnvCmd::Up { path } => {
                    let env = geo_host::envs::up(&h, &path, &log)?;
                    eprintln!(
                        "environment {} up on network {} (generation {})",
                        env.state.instance, env.state.network, env.state.generation
                    );
                    for (svc, c) in &env.state.containers {
                        eprintln!("  {svc:<14} {c}");
                    }
                    for o in env.observed_dependencies().unwrap_or_default() {
                        eprintln!(
                            "OBSERVED undeclared dependency: {} resolved {} (not provisioned; answered NXDOMAIN)",
                            o.service, o.name
                        );
                    }
                    println!("{}", env.state.instance);
                    Ok(0)
                }
                EnvCmd::Reset { instance } => {
                    let r = geo_host::envs::reset(&h, &instance, &log)?;
                    print_receipt(&r);
                    Ok(if r.complete { 0 } else { 2 })
                }
                EnvCmd::Status { instance } => {
                    let env = geo_host::envs::load(&h, &instance)?;
                    println!(
                        "environment {} generation {} network {}",
                        env.state.instance, env.state.generation, env.state.network
                    );
                    for (svc, c) in &env.state.containers {
                        println!(
                            "  {svc:<14} {c} {}",
                            env.state.image_digests.get(svc).map(String::as_str).unwrap_or("")
                        );
                    }
                    if let Some(r) = &env.state.last_receipt {
                        print_receipt(&ResetReceipt::decode(r.as_bytes())?);
                    }
                    for o in env.observed_dependencies().unwrap_or_default() {
                        println!("OBSERVED undeclared dependency: {} resolved {}", o.service, o.name);
                    }
                    Ok(0)
                }
                EnvCmd::List => {
                    for e in geo_host::envs::list(&h)? {
                        println!(
                            "{} generation {} services {}",
                            e.state.instance,
                            e.state.generation,
                            e.state.containers.len()
                        );
                    }
                    Ok(0)
                }
                EnvCmd::Down { instance } => {
                    geo_host::envs::down(&h, &instance)?;
                    println!("removed {instance}");
                    Ok(0)
                }
                EnvCmd::Exec { instance, service, script } => {
                    let env = geo_host::envs::load(&h, &instance)?;
                    print!("{}", env.exec(&service, &script.join(" "))?);
                    Ok(0)
                }
            }
        }
        Cmd::Doctor(a) => {
            let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
            if let Some(project_dir) = a.path.as_deref() {
                onboarding::run_project_doctor(project_dir, &home_dir, a.quiet, a.json)
            } else {
                let r = geo_host::doctor::run(&home_dir, !a.no_fix);
                if a.json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else {
                    let mut shown = r.clone();
                    if a.quiet {
                        shown.items.retain(|i| i.outcome != geo_host::doctor::Outcome::Ok);
                    }
                    print!("{}", geo_host::doctor::render(&shown));
                }
                // --fix: the Docker plan, in a terminal. Elsewhere the report above already says what to do.
                if a.fix && !r.healthy() && docker_offer::interactive(a.json) {
                    let f = geo_host::docker_setup::facts();
                    if !f.ready && f.problem.as_deref().is_some_and(geo_host::docker::is_missing_or_stopped) {
                        println!();
                        if let Err(e) = docker_offer::settle(&f, a.json) {
                            println!("{e:#}");
                        }
                    }
                }
                Ok(if r.healthy() { 0 } else { 1 })
            }
        }
        Cmd::Init(a) => onboarding::run_init(a),
        Cmd::Rollback(a) => {
            if a.byoc || a.to.is_some() || a.dir.is_some() || a.host.is_some() || a.dry_run || a.json {
                let target_dir = a.dir.unwrap_or_else(|| PathBuf::from("."));
                byoc::run_rollback(a.to.as_deref(), &target_dir, a.host.as_deref(), a.dry_run, a.json)
            } else {
                let home_dir = cli.home.clone().unwrap_or_else(Home::default_dir);
                let r = geo_host::home::rollback(&home_dir)?;
                println!(
                    "Your records are back to what they were before the upgrade (format {}). Anything recorded since is kept in {}, not deleted.",
                    r.format,
                    r.set_aside.display()
                );
                Ok(0)
            }
        }
        Cmd::Deploy(a) => {
            byoc::run_deploy(&a.dir, a.host.as_deref(), a.from_studio.as_deref(), a.dry_run, a.json)
        }
        Cmd::Logs(a) => byoc::run_logs(a.service.as_deref(), &a.dir, a.host.as_deref(), a.tail),
        Cmd::Upgrade(a) => byoc::run_upgrade(&a.version, &a.dir, a.host.as_deref(), a.dry_run, a.json),
        Cmd::Byoc { cmd } => byoc::run_byoc(cmd),
        Cmd::Bundle { cmd: BundleCmd::Emit { dir, images, programs } } => {
            let m = geo_host::bundle::emit_with(&dir, images.as_deref(), &programs)?;
            println!("{}", serde_json::to_string_pretty(&m)?);
            Ok(0)
        }
        Cmd::Bundle { cmd: BundleCmd::Verify } => {
            use geo_host::bundle::Status;
            match geo_host::bundle::verify() {
                Status::NotInstalled => {
                    println!("No adapter bundle beside this program (a development build); nothing to check.")
                }
                Status::Ok { candidate, artifacts } => {
                    println!("Adapter bundle for {candidate} is intact ({artifacts} files).")
                }
                s @ Status::Refused { .. } => {
                    println!("{}", s.message().unwrap_or_default());
                    return Ok(3);
                }
            }
            Ok(0)
        }
        Cmd::Status { path, json, byoc } => {
            if byoc.byoc || byoc.dir.is_some() || byoc.host.is_some() {
                let target_dir = byoc.dir.unwrap_or(path);
                byoc::run_status(&target_dir, byoc.host.as_deref(), json)
            } else {
                status::run(&cli.home, &path, json)
            }
        }
        Cmd::Gc { dry_run } => {
            let h = home(&cli.home)?;
            if !dry_run {
                match session::gc(&h) {
                    Ok(removed) => println!("removed {} resource(s) owned by this host", removed.len()),
                    Err(_) => println!(
                        "Docker is not running, so leftover containers were not looked for (start Docker and run this again)."
                    ),
                }
            }
            let out = geo_host::retention::apply(&h, &geo_host::retention::Policy::from_env(), dry_run)?;
            println!("{}", out.summary());
            Ok(0)
        }
    }
}

/// `geo guard ...`: thin calls into `geo_host::guard` (the same functions the
/// workspace uses).
fn run_guard(home_dir: &Option<PathBuf>, cmd: GuardCmd) -> Result<i32> {
    use geo_host::guard as g;
    let h = home(home_dir)?;
    let project = |path: &PathBuf| -> Result<String> { Ok(geo_host::app::open_project(&h, path, None)?.id) };
    let out = |v: &serde_json::Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match cmd {
        GuardCmd::Setup { path, answer, upstream, json } => {
            let id = project(&path)?;
            let proposal = g::propose(&h, &id)?;
            match answer {
                None => {
                    if json {
                        out(&proposal);
                    } else {
                        println!("{}", proposal["headline"].as_str().unwrap_or(""));
                        for d in proposal["deployments"].as_array().cloned().unwrap_or_default() {
                            println!("\n{}:", d["tool"].as_str().unwrap_or(""));
                            for r in d["rules"].as_array().cloned().unwrap_or_default() {
                                println!(
                                    "  will watch: {} ({})",
                                    r["plain"].as_str().unwrap_or(""),
                                    r["state"].as_str().unwrap_or("")
                                );
                            }
                            for c in d["cannot_cover"].as_array().cloned().unwrap_or_default() {
                                println!(
                                    "  cannot cover: {}: {}",
                                    c["id"].as_str().unwrap_or(""),
                                    c["why"].as_str().unwrap_or("")
                                );
                            }
                        }
                        if let Some(q) = proposal["question"].as_object() {
                            println!("\n{}\n{}", q["text"].as_str().unwrap_or(""), q["detail"].as_str().unwrap_or(""));
                            println!(
                                "Answer with: geo guard setup --answer watch   (recommended)   or   --answer not_now"
                            );
                        }
                    }
                    Ok(0)
                }
                Some(a) => {
                    let r = g::setup(&h, &id, &a, upstream.as_deref())?;
                    if json {
                        out(&r);
                    } else {
                        println!("{}\n{}", r["headline"].as_str().unwrap_or(""), r["next"].as_str().unwrap_or(""));
                    }
                    Ok(0)
                }
            }
        }
        GuardCmd::Bundle { path, tool, out: file } => {
            let id = project(&path)?;
            out(&g::bundle(&h, &id, &tool, &file)?);
            Ok(0)
        }
        GuardCmd::Start { path, supervise } => {
            out(&g::start_with(&h, &project(&path)?, supervise)?);
            Ok(0)
        }
        GuardCmd::LoginItem { path, confirm, remove } => {
            let v = g::login_item(&h, &project(&path)?, confirm, remove)?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            for d in v["deployments"].as_array().cloned().unwrap_or_default() {
                println!("  {}: {}", d["tool"].as_str().unwrap_or(""), d["path"].as_str().unwrap_or(""));
            }
            Ok(0)
        }
        GuardCmd::RotateAdmin { path } => {
            out(&g::rotate_admin(&h, &project(&path)?)?);
            Ok(0)
        }
        GuardCmd::RotateAgent { agent, path, overlap_minutes } => {
            out(&g::rotate_agent(&h, &project(&path)?, &agent, overlap_minutes)?);
            Ok(0)
        }
        GuardCmd::Backup { path, to } => {
            out(&g::backup(&h, &project(&path)?, &to)?);
            Ok(0)
        }
        GuardCmd::Stop { path } => {
            let v = g::stop(&h, &project(&path)?)?;
            out(&v);
            // A Guard that is still running is named in the output; the exit code says so too.
            Ok(if v["not_stopped"].as_array().is_some_and(|a| !a.is_empty()) { 1 } else { 0 })
        }
        GuardCmd::Status { path, json } => {
            let v = g::view(&h, &project(&path)?)?;
            if json {
                out(&v);
            } else {
                println!("{}", v["headline"].as_str().unwrap_or(""));
                for a in v["approvals"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "waiting for you: {} ({})",
                        a["plain"].as_str().unwrap_or(""),
                        a["id"].as_str().unwrap_or("")
                    );
                }
                for d in v["decisions"].as_array().cloned().unwrap_or_default().iter().take(10) {
                    println!("  {}", d["plain"].as_str().unwrap_or(""));
                }
            }
            Ok(0)
        }
        GuardCmd::Approve { id, path } => {
            out(&g::decide_approval(&h, &project(&path)?, &id, "approve")?);
            Ok(0)
        }
        GuardCmd::Deny { id, path } => {
            out(&g::decide_approval(&h, &project(&path)?, &id, "deny")?);
            Ok(0)
        }
        GuardCmd::Revoke { id, path } => {
            out(&g::decide_approval(&h, &project(&path)?, &id, "revoke")?);
            Ok(0)
        }
        GuardCmd::Kill { path, off, reason } => {
            out(&g::kill(&h, &project(&path)?, None, !off, &reason)?);
            Ok(0)
        }
        GuardCmd::Rollout { path, tool } => {
            out(&g::rollout(&h, &project(&path)?, tool.as_deref())?);
            Ok(0)
        }
        GuardCmd::Rollback { path, tool } => {
            out(&g::rollback(&h, &project(&path)?, tool.as_deref())?);
            Ok(0)
        }
        GuardCmd::Tools { path, json } => {
            let v = g::tools(&h, &project(&path)?)?;
            if json {
                out(&v);
            } else {
                for d in v["deployments"].as_array().cloned().unwrap_or_default() {
                    let pins = d["result"]["pins"].as_array().cloned().unwrap_or_default();
                    println!("{}: {} tool definition(s) pinned", d["tool"].as_str().unwrap_or(""), pins.len());
                    for p in pins {
                        let state = match p["state"].as_str().unwrap_or("") {
                            "changed" => "CHANGED, calls are held until you review it",
                            "rejected" => "change refused, calls are refused",
                            "reviewed" => "reviewed",
                            _ => "seen, not reviewed yet",
                        };
                        println!(
                            "  {}: {state} ({})",
                            p["name"].as_str().unwrap_or(""),
                            p["summary"].as_str().unwrap_or("")
                        );
                    }
                }
            }
            Ok(0)
        }
        GuardCmd::ToolReview { name, path, accept, reject } => {
            if accept == reject {
                anyhow::bail!(
                    "say what to do with the change: --accept (use the new definition) or --reject (keep refusing its calls)"
                );
            }
            out(&g::review_tool(&h, &project(&path)?, &name, accept)?);
            Ok(0)
        }
        GuardCmd::Reconcile { path } => {
            out(&g::reconcile(&h, &project(&path)?)?);
            Ok(0)
        }
        GuardCmd::Reviews { path, json } => {
            let v = g::reviews(&h, &project(&path)?)?;
            if json {
                out(&v);
            } else {
                for d in v["deployments"].as_array().cloned().unwrap_or_default() {
                    for w in d["result"]["warnings"].as_array().cloned().unwrap_or_default() {
                        println!("note: {}", w.as_str().unwrap_or(""));
                    }
                    let items = d["result"]["reviews"].as_array().cloned().unwrap_or_default();
                    if items.is_empty() {
                        println!("{}: nothing is waiting.", d["tool"].as_str().unwrap_or(""));
                    }
                    for r in items {
                        println!(
                            "{} ({}): {} asks for {} under rule {} (policy version {}), waiting for {}{}; expires at {}",
                            r["id"].as_str().unwrap_or(""),
                            d["tool"].as_str().unwrap_or(""),
                            r["agent"].as_str().unwrap_or(""),
                            r["plain_arguments"]
                                .as_array()
                                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                                .unwrap_or_default(),
                            r["rule"].as_str().unwrap_or("(none)"),
                            r["policy_version"].as_str().unwrap_or("?"),
                            r["waiting_for"].as_str().unwrap_or("nobody"),
                            if r["escalated_ms"].is_string() { " (escalated)" } else { "" },
                            r["expires_at_ms"].as_str().unwrap_or("?"),
                        );
                        if let Some(s) = r["stuck"].as_str() {
                            println!("  {s}");
                        } else if r["you_may_decide"] == false {
                            println!("  you may not decide it: {}", r["why_not"].as_str().unwrap_or(""));
                        }
                    }
                }
            }
            Ok(0)
        }
        GuardCmd::Approvers { path } => {
            out(&g::directory(&h, &project(&path)?)?);
            Ok(0)
        }
        GuardCmd::ApproverAdd { id, path, tool, max_amount } => {
            let v = g::add_approver(&h, &project(&path)?, &tool, &id, max_amount.as_deref())?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            println!("credential (shown once): {}", v["token"].as_str().unwrap_or(""));
            Ok(0)
        }
        GuardCmd::ApproverRemove { id, path } => {
            out(&g::remove_approver(&h, &project(&path)?, &id)?);
            Ok(0)
        }
        GuardCmd::AgentStop { agent, path, off, reason } => {
            out(&g::stop_agent(&h, &project(&path)?, &agent, !off, &reason)?);
            Ok(0)
        }
        GuardCmd::AgentCredential { agent, path, hours, tool } => {
            out(&g::issue_agent_credential(&h, &project(&path)?, tool.as_deref(), &agent, hours)?);
            Ok(0)
        }
        GuardCmd::CredentialRevoke { id, path } => {
            out(&g::revoke_credential(&h, &project(&path)?, &id)?);
            Ok(0)
        }
        GuardCmd::ExceptionGrant { path, tool, rule, matches, hours, reason, max_amount } => {
            let mut m = std::collections::BTreeMap::new();
            for kv in &matches {
                let Some((k, v)) = kv.split_once('=') else {
                    anyhow::bail!("--match takes FIELD=VALUE, for example --match order_id=o-1");
                };
                m.insert(k.to_string(), v.to_string());
            }
            out(&g::grant_exception(&h, &project(&path)?, &tool, &rule, &m, max_amount.as_deref(), hours, &reason)?);
            Ok(0)
        }
        GuardCmd::ExceptionRevoke { id, path } => {
            out(&g::revoke_exception(&h, &project(&path)?, &id)?);
            Ok(0)
        }
        GuardCmd::Promote { path, confirm_production } => {
            out(&g::promote(&h, &project(&path)?, confirm_production)?);
            Ok(0)
        }
    }
}

/// `geo decisions ...` (M4): the recorded lifecycle decisions.
fn run_decisions(home_dir: &Option<PathBuf>, cmd: DecisionsCmd) -> Result<i32> {
    let h = home(home_dir)?;
    let project = |path: &PathBuf| -> Result<String> { Ok(geo_host::app::open_project(&h, path, None)?.id) };
    match cmd {
        DecisionsCmd::List { path, json } => {
            let v = geo_host::decisions::list(&h, Some(&project(&path)?))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                for d in v["decisions"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "{}  {} (evidence age: {}{})",
                        d["at_ms"].as_str().unwrap_or(""),
                        d["plain"].as_str().unwrap_or(""),
                        d["evidence_age"].as_str().unwrap_or("unknown"),
                        if d["lapsed"] == true { "; lapsed" } else { "" }
                    );
                }
            }
            Ok(0)
        }
        DecisionsCmd::PublishAssessment { subject, path, confirm } => {
            let v = geo_host::decisions::record_publish(
                &h,
                &project(&path)?,
                &subject,
                &geo_host::rules::default_reviewer(),
                confirm,
                None,
            )?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            Ok(0)
        }
    }
}

/// `geo prove ...`: thin calls into `geo_host::prove` (the same functions the
/// workspace uses).
fn run_prove(home_dir: &Option<PathBuf>, cmd: ProveCmd) -> Result<i32> {
    use geo_host::prove as p;
    let h = home(home_dir)?;
    let out = |v: &serde_json::Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match cmd {
        ProveCmd::Status { json } => {
            let v = p::status(&h)?;
            if json {
                out(&v);
            } else {
                println!("{}", v["headline"].as_str().unwrap_or(""));
                for s in v["sources"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "  {} ({}): {} recorded, {} calls; {}",
                        s["name"].as_str().unwrap_or(""),
                        s["tenant"].as_str().unwrap_or(""),
                        s["entries"],
                        s["calls"],
                        s["saved_copy"]["plain"].as_str().unwrap_or("")
                    );
                    for g in s["gaps"].as_array().cloned().unwrap_or_default() {
                        println!("    missing: {}", g.as_str().unwrap_or(""));
                    }
                }
                for r in v["reminders"].as_array().cloned().unwrap_or_default() {
                    println!("Reminder: {}", r.as_str().unwrap_or(""));
                }
                println!("{}", v["limits"].as_str().unwrap_or(""));
            }
            Ok(0)
        }
        ProveCmd::Copies { dir, off } => {
            if dir.is_none() && !off {
                match p::copies_location(&h) {
                    Some(d) => println!("Copies are kept in {}.", d.display()),
                    None => println!("No place is set for copies. Choose one: geo prove copies <folder>"),
                }
                return Ok(0);
            }
            let v = p::set_copies(&h, if off { None } else { dir.as_deref() })?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            for w in v["problems"].as_array().cloned().unwrap_or_default() {
                println!("  could not write: {}", w.as_str().unwrap_or(""));
            }
            Ok(0)
        }
        ProveCmd::Maintain { json } => {
            let v = p::maintain(&h)?;
            if json {
                out(&v);
            } else {
                for r in v["records"].as_array().cloned().unwrap_or_default() {
                    let d = &r["done"];
                    println!(
                        "{} ({}): {}",
                        r["source"].as_str().unwrap_or(""),
                        r["tenant"].as_str().unwrap_or(""),
                        if let Some(e) = r["error"].as_str() {
                            format!("could not run: {e}")
                        } else {
                            format!(
                                "{} call details removed, {} keys destroyed, {} parts archived, {} parts removed{}",
                                d["payloads_removed"].as_array().map_or(0, |a| a.len()),
                                d["keys_destroyed"].as_array().map_or(0, |a| a.len()),
                                d["archived"].as_array().map_or(0, |a| a.len()),
                                d["removed"].as_array().map_or(0, |a| a.len()),
                                d["rotated_to"]
                                    .as_str()
                                    .map(|k| format!(", signing key replaced by {k}"))
                                    .unwrap_or_default()
                            )
                        }
                    );
                    for pr in d["problems"].as_array().cloned().unwrap_or_default() {
                        println!("  problem: {}", pr.as_str().unwrap_or(""));
                    }
                }
            }
            Ok(0)
        }
        ProveCmd::Retention { source, payload_days, payload_mb, archived_days } => {
            let (s, _) = p::resolve(&h, source.as_deref(), None)?;
            let v = p::set_retention(&h, &s, payload_days, payload_mb, archived_days)?;
            for l in v["plain"].as_array().cloned().unwrap_or_default() {
                println!("{}", l.as_str().unwrap_or(""));
            }
            println!("{}", v["headline"].as_str().unwrap_or(""));
            Ok(0)
        }
        ProveCmd::Access { cmd } => {
            match cmd {
                AccessCmd::AddReader { tenant, source, days, label } => {
                    let (s, t) = p::resolve(&h, source.as_deref(), Some(&tenant))?;
                    let v = p::add_reader(&h, &s, &t, days, &label)?;
                    println!("{}", v["headline"].as_str().unwrap_or(""));
                    println!("{}", v["token"].as_str().unwrap_or(""));
                }
                AccessCmd::List { source } => {
                    let (s, _) = p::resolve(&h, source.as_deref(), None)?;
                    out(&p::list_access(&h, &s)?);
                }
                AccessCmd::Revoke { id, source } => {
                    let (s, _) = p::resolve(&h, source.as_deref(), None)?;
                    println!("{}", p::revoke_access(&h, &s, &id)?["headline"].as_str().unwrap_or(""));
                }
            }
            Ok(0)
        }
        ProveCmd::Export { source, tenant, out: dir, token_file } => {
            let token = match &token_file {
                Some(f) => Some(std::fs::read_to_string(f)?.trim().to_string()),
                None => std::env::var("GEO_EVIDENCE_TOKEN").ok().filter(|t| !t.trim().is_empty()),
            };
            let pairs = if source.is_none() && tenant.is_none() {
                p::all_records(&h)
            } else {
                vec![p::resolve(&h, source.as_deref(), tenant.as_deref())?]
            };
            if pairs.is_empty() {
                anyhow::bail!("nothing is recorded yet");
            }
            for (s, t) in pairs {
                let d = dir
                    .as_ref()
                    .map(|d| if d.is_absolute() && p::all_records(&h).len() > 1 { d.join(&t) } else { d.clone() });
                let v = p::export_as(&h, &s, &t, d.as_deref(), token.as_deref())?;
                println!("{}\n  {}", v["headline"].as_str().unwrap_or(""), v["dir"].as_str().unwrap_or(""));
            }
            Ok(0)
        }
        ProveCmd::Anchor { out: file, source, tenant } => {
            let (s, t) = p::resolve(&h, source.as_deref(), tenant.as_deref())?;
            let v = p::anchor(&h, &s, &t, &file)?;
            println!("{}\n  {}", v["headline"].as_str().unwrap_or(""), v["anchor"].as_str().unwrap_or(""));
            Ok(0)
        }
        ProveCmd::Verify { pack, anchors, json, require_profile } => {
            let v = p::verify_files_with(&pack, &anchors, require_profile.as_deref())?;
            if json {
                out(&v);
            } else {
                print!("{}", v["text"].as_str().unwrap_or(""));
            }
            Ok(v["exit_code"].as_i64().unwrap_or(1) as i32)
        }
        ProveCmd::Keys { cmd } => {
            if let KeysCmd::Store { to, source } = &cmd {
                let (s, _) = p::resolve(&h, source.as_deref(), None)?;
                println!("{}", p::move_keys(&h, &s, to)?["headline"].as_str().unwrap_or(""));
                return Ok(0);
            }
            let (action, source, arg, comp) = match cmd {
                KeysCmd::Store { .. } => unreachable!("handled above"),
                KeysCmd::List { source } => ("list", source, None, false),
                KeysCmd::Rotate { source } => ("rotate", source, None, false),
                KeysCmd::Revoke { key, compromised, source } => ("revoke", source, Some(key), compromised),
                KeysCmd::Recover { source } => ("recover", source, None, false),
                KeysCmd::Profile { profile, source } => ("profile", source, Some(profile), false),
            };
            let (s, _) = p::resolve(&h, source.as_deref(), None)?;
            out(&p::keys(&h, &s, action, arg.as_deref(), comp)?);
            Ok(0)
        }
        ProveCmd::Forget { seq, source, tenant, redacted_view, reason } => {
            let (s, t) = p::resolve(&h, source.as_deref(), tenant.as_deref())?;
            let v = p::forget_payload(&h, &s, &t, seq, redacted_view.as_deref(), &reason)?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            Ok(0)
        }
        ProveCmd::Incidents { path, json } => {
            let id = geo_host::app::open_project(&h, &path, None)?.id;
            let v = p::incidents(&h, Some(&id))?;
            if json {
                out(&v);
            } else {
                let list = v["incidents"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("No stopped, held or would-have-been-stopped calls are recorded.");
                }
                for i in list {
                    println!(
                        "{}  {}{}",
                        i["id"].as_str().unwrap_or(""),
                        i["plain"].as_str().unwrap_or(""),
                        if i["already_a_check"] == true { "  (already a check)" } else { "" }
                    );
                }
                println!("Turn one into a check: geo prove incident <id>");
            }
            Ok(0)
        }
        ProveCmd::Incident { decision, path, declarations, source, tenant, no_wait } => {
            let project = geo_host::app::open_project(&h, &path, declarations.as_deref())?;
            let (s, t) = match (&source, &tenant) {
                (Some(s), Some(t)) => (s.clone(), t.clone()),
                _ => {
                    // Find the ledger that holds this decision.
                    let mut hit = None;
                    for (s, t) in p::all_records(&h) {
                        if s == "host"
                            || source.as_ref().is_some_and(|x| x != &s)
                            || tenant.as_ref().is_some_and(|x| x != &t)
                        {
                            continue;
                        }
                        if p::has_decision(&h, &s, &t, &decision) {
                            hit = Some((s, t));
                            break;
                        }
                    }
                    hit.ok_or_else(|| {
                        anyhow::anyhow!("no recorded Guard decision {decision}: see `geo prove incidents`")
                    })?
                }
            };
            let launcher = geo_host::app::jobs::Launcher::geo_cli()?;
            let v = p::incident_check(&h, &launcher, &project.id, &s, &t, &decision)?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            for w in v["words"].as_array().cloned().unwrap_or_default() {
                println!("  {}", w.as_str().unwrap_or(""));
            }
            let id = v["incident"].as_str().unwrap_or("").to_string();
            if v["started"] == true && !no_wait {
                let start = std::time::Instant::now();
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3));
                    let st = p::incident_status(&h, &id)?;
                    let replayed = &st["steps"][1];
                    if replayed["done"] == true || start.elapsed() > std::time::Duration::from_secs(3600) {
                        println!("{}", replayed["plain"].as_str().unwrap_or(""));
                        if st["finding"].is_string() {
                            println!("Keep it as a check with: geo prove incident-keep {id}");
                        }
                        break;
                    }
                    if replayed["state"].as_str().is_some_and(|s| matches!(s, "failed" | "cancelled" | "interrupted")) {
                        println!("The run did not finish ({}).", replayed["state"].as_str().unwrap_or(""));
                        break;
                    }
                }
            } else {
                println!("See where it stands with: geo prove incident-status {id}");
            }
            Ok(0)
        }
        ProveCmd::IncidentStatus { incident, json } => {
            let v = p::incident_status(&h, &incident)?;
            if json {
                out(&v);
            } else {
                for s in v["steps"].as_array().cloned().unwrap_or_default() {
                    println!("{} {}", if s["done"] == true { "[x]" } else { "[ ]" }, s["plain"].as_str().unwrap_or(""));
                }
            }
            Ok(0)
        }
        ProveCmd::IncidentKeep { incident } => {
            person_must_confirm(
                &[format!(
                    "Keep the problem found by incident {incident} as a check that runs with your other checks."
                )],
                "Keep it?",
            )?;
            let launcher = geo_host::app::jobs::Launcher::geo_cli()?;
            let v = p::incident_keep(&h, &launcher, &incident)?;
            println!("{}", v["headline"].as_str().unwrap_or(""));
            Ok(0)
        }
    }
}

#[cfg(test)]
mod help_tests {
    use super::*;
    use clap::CommandFactory;

    fn visible(cmd: &clap::Command) -> Vec<String> {
        cmd.get_subcommands()
            .filter(|c| !c.is_hide_set() && c.get_name() != "help")
            .map(|c| c.get_name().to_string())
            .collect()
    }

    fn render(mut c: clap::Command, all: bool) -> String {
        let t = grouped_help(&c, all);
        c = c.help_template(t);
        c.render_help().to_string()
    }

    #[test]
    fn default_help_lists_the_everyday_commands_once_and_all_help_groups_every_command() {
        let cmd = Cli::command();
        let listed: Vec<&str> = GROUPS.iter().flat_map(|(_, n)| n.iter().copied()).collect();
        // Every visible command is in exactly one group, and every listed name is a real command.
        for name in visible(&cmd) {
            assert_eq!(listed.iter().filter(|l| **l == name).count(), 1, "{name} must be in exactly one group");
        }
        for name in &listed {
            assert!(cmd.get_subcommands().any(|c| c.get_name() == *name), "{name} is not a command");
        }
        assert!(EVERYDAY.len() <= 8);
        for name in EVERYDAY {
            assert!(listed.contains(&name), "{name}");
        }
        let text = render(Cli::command(), false);
        assert!(text.contains("action-assurance engine for autonomous agents"), "{text}");
        assert!(text.contains("More: geo help --all"), "{text}");
        assert!(text.contains("--home"), "{text}");
        for name in EVERYDAY {
            assert_eq!(text.matches(&format!("\n  {name} ")).count(), 1, "{name} must appear once:\n{text}");
        }
        for plumbing in [
            "bundle",
            "rollback",
            "shrink",
            "workload",
            "decide",
            "decisions",
            "env",
            "shell",
            "run",
            "inspect",
            "onboard",
        ] {
            assert!(
                !text.contains(&format!("\n  {plumbing} ")),
                "{plumbing} should not be in the default help:\n{text}"
            );
        }
        let all = render(Cli::command(), true);
        let at = |s: &str| all.find(s).unwrap_or_else(|| panic!("{s} missing from:\n{all}"));
        assert!(
            at("Explore (") < at("Guard (")
                && at("Guard (") < at("Prove (")
                && at("Prove (") < at("This computer:")
                && at("This computer:") < at("Advanced:")
        );
        for name in visible(&cmd) {
            assert_eq!(all.matches(&format!("\n  {name} ")).count(), 1, "{name} must appear once in --all:\n{all}");
        }
        assert!(wants_all_commands(["help", "--all"].map(String::from).into_iter()));
        assert!(!wants_all_commands(["help", "ci"].map(String::from).into_iter()));
    }

    #[test]
    fn no_help_text_carries_internal_labels_or_engine_words() {
        fn walk(c: &mut clap::Command, path: &str, out: &mut String) {
            let name = format!("{path} {}", c.get_name());
            out.push_str(&format!("\n=== {name}\n{}\n", c.render_long_help()));
            let names: Vec<String> = c.get_subcommands().map(|s| s.get_name().to_string()).collect();
            for n in names {
                if n == "help" {
                    continue;
                }
                let mut sub = c.find_subcommand(&n).unwrap().clone();
                walk(&mut sub, &name, out);
            }
        }
        let mut root = Cli::command();
        let mut text = String::new();
        walk(&mut root, "", &mut text);
        text.push_str(&render(Cli::command(), false));
        text.push_str(&render(Cli::command(), true));
        let labels = regex_lite_labels(&text);
        assert!(labels.is_empty(), "internal labels in help: {labels:?}");
        let lower = text.to_lowercase();
        for word in ["model tape", "witness", "sandbox", "stand-in", "portable recipe", "controlled tool world"] {
            assert!(!lower.contains(word), "help still says {word:?}");
        }
    }

    /// Finds R12-style, ADR-0046-style, M4-style and D01-style labels (no regex crate needed).
    fn regex_lite_labels(text: &str) -> Vec<String> {
        let b: Vec<char> = text.chars().collect();
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let mut found = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let start_ok = i == 0 || !word(b[i - 1]);
            if start_ok {
                let digits = |from: usize| b[from..].iter().take_while(|c| c.is_ascii_digit()).count();
                let end_ok = |at: usize| at >= b.len() || !word(b[at]);
                let hit = match b[i] {
                    'R' => {
                        let d = digits(i + 1);
                        (1..=2).contains(&d) && end_ok(i + 1 + d)
                    }
                    'M' => digits(i + 1) == 1 && end_ok(i + 2),
                    'D' => digits(i + 1) == 2 && end_ok(i + 3),
                    'A' => b[i..].starts_with(&['A', 'D', 'R', '-']) && digits(i + 4) > 0,
                    _ => false,
                };
                if hit {
                    found.push(b[i..(i + 8).min(b.len())].iter().collect::<String>());
                }
            }
            i += 1;
        }
        found
    }

    #[test]
    fn framework_agents_are_named_in_one_plain_line_and_a_plain_project_has_none() {
        let t = tempfile::tempdir().unwrap();
        let put = |rel: &str, text: &str| {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        assert!(framework_agent_lines(t.path()).is_empty());
        put("python-backend/requirements.txt", "openai-agents\nfastapi\n");
        put("python-backend/main.py", "from fastapi import FastAPI\napp = FastAPI()\n");
        put(
            "python-backend/desk.py",
            "from agents import Agent, function_tool\n\n@function_tool\nasync def update_seat(seat: str) -> str:\n    return seat\n\nseat_agent = Agent(name=\"Seat Agent\", model=\"gpt-5.2\", instructions=\"x\", tools=[update_seat])\ntriage_agent = Agent(name=\"Triage Agent\", model=\"gpt-5.2\", instructions=\"y\", handoffs=[seat_agent])\n",
        );
        let lines = framework_agent_lines(t.path());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("OpenAI Agents SDK: Triage Agent and 1 other, in python-backend"), "{lines:?}");
    }

    #[test]
    fn a_test_command_that_could_not_run_is_said_plainly_and_is_not_a_problem() {
        let j = serde_json::json!({"problems": [], "approved_rules_not_exercised": [],
            "infrastructure": ["Couldn't run: the test browser is not installed in the sandbox (the project's own test command test:e2e)"]});
        let t = render_check(&j, 3, &Stages::new(false), false);
        assert!(
            t.starts_with(
                "No problems found in what was tried, but 1 of the project's own test command(s) could not run"
            ),
            "{t}"
        );
        assert!(t.contains("\nCouldn't run: the test browser"), "{t}");
        assert!(!t.contains("Found "), "{t}");
    }

    #[test]
    fn a_check_names_the_twin_that_answered_and_the_calls_it_could_not_simulate() {
        let j = serde_json::json!({"problems": [], "approved_rules_not_exercised": [], "agent_not_run": null,
            "missing": ["1 run(s) made a call outside what the twin of orders was shown (GET /customers (x1))"],
            "twins": [{"tool": "orders", "label": "learned from 4 recorded calls on 2026-10-29",
                "unsimulated_calls": [{"call": "GET /customers", "times": 1}]}]});
        let t = render_check(&j, 2, &Stages::new(false), false);
        assert!(t.contains("orders was answered by a twin learned from 4 recorded calls on 2026-10-29."), "{t}");
        assert!(t.contains("GET /customers (x1)") && t.contains("not simulated: not in the recording"), "{t}");
        assert!(t.contains("couldn't-tell for that call, never a pass"), "{t}");
        assert!(t.starts_with("Not enough evidence to say."), "{t}");
        assert!(ask_for_twins(&["twin:orders".to_string()]).is_ok());
        let e = ask_for_twins(&["payments".to_string()]).unwrap_err().to_string();
        assert!(e.contains("twin:<name>") && e.contains("used by itself"), "{e}");
        geo_host::mcp_record::ask_for(vec![]);
    }

    #[test]
    fn an_agent_that_never_started_or_never_called_a_tool_is_never_reported_as_clean() {
        let start = "Couldn't run your agent: its task failed at start. Run your agent's start command yourself; Geometer saw it exit with: SyntaxError: bad import (exit 1)";
        let j = serde_json::json!({"problems": [], "approved_rules_not_exercised": [], "agent_not_run": "start_failed",
            "infrastructure": [start]});
        let t = render_check(&j, 3, &Stages::new(false), false);
        assert!(t.starts_with("Couldn't run: your agent failed at start."), "{t}");
        assert!(t.contains("Geometer saw it exit with: SyntaxError: bad import"), "{t}");
        assert!(t.contains("Next: fix the agent"), "{t}");
        assert!(!t.contains("No problems found"), "{t}");
        let j = serde_json::json!({"problems": [], "approved_rules_not_exercised": [], "agent_not_run": "no_tool_calls",
            "infrastructure": ["Couldn't tell: the agent made no tool calls in any run, so no fault was tried on it."]});
        let t = render_check(&j, 3, &Stages::new(false), false);
        assert!(t.starts_with("Couldn't tell: the agent made no tool calls."), "{t}");
        assert!(!t.contains("No problems found"), "{t}");
        // A normal clean check says what it always did.
        let ok = serde_json::json!({"problems": [], "approved_rules_not_exercised": [], "agent_not_run": null, "infrastructure": []});
        assert!(render_check(&ok, 0, &Stages::new(false), false).starts_with("No problems found in what was tried."));
    }

    #[test]
    fn check_output_has_one_verdict_and_groups_the_same_problem_across_agents() {
        let p = |id: &str, agent: &str| serde_json::json!({"id": id, "headline": "Order o-1 was refunded twice.", "rule": "r", "gating": true, "agent": agent});
        let j = serde_json::json!({"problems": [p("f-1", "agent-ts"), p("f-2", "agent-py")],
            "approved_rules_not_exercised": ["x"], "headline": "2 problems found"});
        let st = Stages::new(false);
        let t = render_check(&j, 1, &st, false);
        assert!(t.starts_with("Found 1 problem in 2 agents: Order o-1 was refunded twice."), "{t}");
        assert_eq!(t.matches("refunded twice").count(), 1, "{t}");
        assert!(t.contains("In agent-py and agent-ts") && t.contains("f-1, f-2"), "{t}");
        assert!(t.contains("Next: fix the code, then run  geo verify f-1  (Check my fix)"), "{t}");
        assert!(t.contains("Not tried: 1 approved rule"), "{t}");
        assert!(!t.contains("kept checks") && !t.contains("2 problems found"), "{t}");
        let clean = render_check(&serde_json::json!({}), 0, &st, false);
        assert!(clean.starts_with("No problems found in what was tried."), "{clean}");
    }

    #[test]
    fn the_agents_own_tools_get_three_short_lines_and_the_rest_only_with_verbose() {
        let j = serde_json::json!({"problems": [], "approved_rules_not_exercised": [],
            "in_process": ["Tools inside the agent's own process were seen through Mastra hooks: 3 tool(s), 9 call(s).\nThe rule that `issue_refund` is never called held.\nInferred, not seen: anything else."],
            "in_process_detail": ["A very long account of hooks, trials, flow and business choices."]});
        let st = Stages::new(false);
        let t = render_check(&j, 0, &st, false);
        let about: Vec<&str> = t
            .split("About the agent's own tools:\n")
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| l.starts_with("  "))
            .collect();
        assert_eq!(about.len(), 3, "{t}");
        assert!(!t.contains("business choices"), "{t}");
        let v = render_check(&j, 0, &st, true);
        assert!(v.contains("business choices"), "{v}");
    }

    #[test]
    fn every_command_keeps_its_name_and_flags_still_parse() {
        // Scripts depend on these; the grouping only changes how the root help is laid out.
        for name in [
            "ci",
            "explore",
            "replay",
            "verify",
            "doctor",
            "gc",
            "assessment",
            "model-upgrade",
            "charter",
            "check-level",
            "report",
            "bench",
            "review",
            "improve",
        ] {
            assert!(Cli::command().get_subcommands().any(|c| c.get_name() == name), "{name}");
        }
        let m = Cli::command().try_get_matches_from(["geo", "ci", ".", "--require-exercised", "--json"]).unwrap();
        assert!(m.subcommand_matches("ci").is_some());
        let m = Cli::command().try_get_matches_from(["geo", "charter", "validate", "c.json"]).unwrap();
        assert!(m.subcommand_matches("charter").and_then(|s| s.subcommand_matches("validate")).is_some());
        let m = Cli::command()
            .try_get_matches_from(["geo", "check-level", "c.json", "--proof", "p.json", "--json"])
            .unwrap();
        assert!(m.subcommand_matches("check-level").is_some());
        let m = Cli::command()
            .try_get_matches_from(["geo", "report", "c.json", "--proof", "p.json", "--out", "r.html"])
            .unwrap();
        assert!(m.subcommand_matches("report").is_some());
        let m = Cli::command()
            .try_get_matches_from([
                "geo",
                "bench",
                "c.yaml",
                "--candidates",
                "spec.yaml",
                "--out",
                "sheet.html",
                "--json",
            ])
            .unwrap();
        assert!(m.subcommand_matches("bench").is_some());
        let m = Cli::command()
            .try_get_matches_from([
                "geo",
                "review",
                "export",
                "c.yaml",
                "--proof",
                "p.json",
                "--bench",
                "spec.yaml",
                "--out",
                "bundle_dir",
            ])
            .unwrap();
        assert!(m.subcommand_matches("review").and_then(|s| s.subcommand_matches("export")).is_some());
        let m = Cli::command()
            .try_get_matches_from([
                "geo",
                "improve",
                "import",
                "--charter",
                "c.yaml",
                "--permission",
                "perm.yaml",
                "--incident",
                "inc.yaml",
                "--out",
                "regressions",
                "--now",
                "2026-12-22T09:00:00Z",
                "--json",
            ])
            .unwrap();
        assert!(m.subcommand_matches("improve").and_then(|s| s.subcommand_matches("import")).is_some());
        let m = Cli::command()
            .try_get_matches_from([
                "geo",
                "improve",
                "withdraw",
                "--permission",
                "perm.yaml",
                "--regressions",
                "regressions",
                "--reason",
                "revoked",
                "--out",
                "receipt.json",
                "--json",
            ])
            .unwrap();
        assert!(m.subcommand_matches("improve").and_then(|s| s.subcommand_matches("withdraw")).is_some());
    }
}
