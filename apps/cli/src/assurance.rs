//! Continuous Agent Assurance CLI commands (`geo assurance ...`):
//!
//! - `geo assurance drift`         — R19b matched-cohort production drift & shadow comparison
//! - `geo assurance incident-loop` — R19c production incident-to-regression loop with exact denominator
//! - `geo assurance report`        — Weekly continuous assurance synthesis & review capacity forecast
//! - `geo assurance schedule`      — Generate scheduled GitHub Actions or cron assurance jobs
//!
//! Runs 100% offline over validated Layer-0 `geo_charter` primitives without
//! touching `$GEO_HOME` or opening network sockets.

use anyhow::{Context, Result};
use clap::Subcommand;
use geo_charter::{
    AssuranceError, Charter, CharterParseError, DEFAULT_MIN_COHORT_SAMPLES, ExpiringPolicyItem,
    build_weekly_assurance_report, compute_review_capacity_forecast, current_utc_iso8601,
    evaluate_production_drift, format_drift_text, format_incident_loop_text,
    format_weekly_assurance_text, load_bench_report_file, load_drift_report_file,
    load_incident_batch_file, load_incident_loop_report_file, load_observation_window_file,
    load_permission_file, read_charter_file_unchecked, render_drift_html,
    render_weekly_assurance_html, run_incident_regression_loop, validate_charter,
};
use std::fs;
use std::path::{Path, PathBuf};

/// Subcommands under `geo assurance`.
#[derive(Subcommand)]
pub(crate) enum AssuranceCmd {
    /// Evaluate matched-cohort production drift and optional operation-paired shadow comparison.
    Drift {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(long, value_name = "CHARTER")]
        charter: PathBuf,
        /// Baseline observation window JSON or YAML file.
        #[arg(long, value_name = "WIN_A")]
        baseline: PathBuf,
        /// Current production observation window JSON or YAML file.
        #[arg(long, value_name = "WIN_B")]
        current: PathBuf,
        /// Optional shadow candidate observation window JSON or YAML file paired by operation_id.
        #[arg(long, value_name = "SHADOW")]
        shadow: Option<PathBuf>,
        /// Minimum matched observations required before reporting sufficient sample size.
        #[arg(long, default_value_t = DEFAULT_MIN_COHORT_SAMPLES, value_name = "N")]
        min_samples: usize,
        /// Optional output path for self-contained flat white-paper HTML drift report.
        #[arg(long, value_name = "HTML")]
        out: Option<PathBuf>,
        /// Print the structured drift report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Process production incidents into isolated doubles-only regression fixtures while preserving the exact non-replayable denominator.
    IncidentLoop {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(long, value_name = "CHARTER")]
        charter: PathBuf,
        /// Path to the single-tenant permission manifest JSON or YAML file.
        #[arg(long, value_name = "PERM")]
        permission: PathBuf,
        /// Path to the production incidents batch JSON or YAML file.
        #[arg(long, value_name = "FILE")]
        incidents: PathBuf,
        /// Root directory where isolated tenant/workflow regression fixtures and custody.jsonl are written.
        #[arg(long, value_name = "DIR")]
        out_regressions: PathBuf,
        /// Optional RFC-3339 timestamp override for deterministic expiry and custody checks.
        #[arg(long, value_name = "ISO")]
        now: Option<String>,
        /// Print the incident-loop report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Build a weekly continuous assurance report combining benchmarks, drift, incident denominators, and review capacity forecasting.
    Report {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(long, value_name = "CHARTER")]
        charter: PathBuf,
        /// Latest BenchReport JSON file (geometer.bench-report/1).
        #[arg(long, value_name = "BENCH")]
        bench: PathBuf,
        /// Optional previous BenchReport JSON file for baseline regression diffing.
        #[arg(long, value_name = "PREV")]
        prev_bench: Option<PathBuf>,
        /// Optional saved DriftReport JSON or YAML file.
        #[arg(long, value_name = "DRIFT")]
        drift: Option<PathBuf>,
        /// Optional saved IncidentLoopReport JSON or YAML file.
        #[arg(long, value_name = "LOOP")]
        incidents: Option<PathBuf>,
        /// Assumed monthly operation volume for human review capacity forecasting.
        #[arg(long, value_name = "N")]
        monthly_volume: Option<u64>,
        /// Declared daily reviewer team capacity for human review capacity forecasting.
        #[arg(long, value_name = "N")]
        reviewer_capacity: Option<u64>,
        /// Optional explicit escalation rate in [0.0, 1.0] (inferred from drift or bench when omitted).
        #[arg(long, value_name = "RATE", allow_hyphen_values = true)]
        escalation_rate: Option<f64>,
        /// Optional permission manifest(s) whose expiry timestamps should be tracked on the report.
        #[arg(long = "permission", value_name = "PERM")]
        permissions: Vec<PathBuf>,
        /// Optional RFC-3339 timestamp override for the report header.
        #[arg(long, value_name = "ISO")]
        now: Option<String>,
        /// Optional output path for self-contained flat white-paper HTML weekly assurance report.
        #[arg(long, value_name = "HTML")]
        out: Option<PathBuf>,
        /// Print the weekly assurance report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Generate a ready-to-use GitHub Actions workflow or cron job for scheduled re-benchmarking and assurance checks.
    Schedule {
        /// Path to the charter YAML or JSON file (geometer.charter/1).
        #[arg(long, value_name = "CHARTER")]
        charter: PathBuf,
        /// Path to the bench candidates spec JSON or YAML file.
        #[arg(long, value_name = "SPEC")]
        candidates: PathBuf,
        /// Recurrence cadence: daily, weekly, or monthly.
        #[arg(long, value_parser = ["daily", "weekly", "monthly"])]
        cadence: String,
        /// Optional baseline BenchReport JSON file for automated regression diffing.
        #[arg(long, value_name = "REPORT")]
        baseline: Option<PathBuf>,
        /// Output schedule format: github-actions (default) or cron.
        #[arg(long, default_value = "github-actions", value_parser = ["github-actions", "cron"])]
        format: String,
        /// Optional output path (prints to stdout when omitted).
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
}

fn load_validated_charter(path: &Path) -> Result<Result<Charter, i32>> {
    let charter = match read_charter_file_unchecked(path) {
        Ok(c) => c,
        Err(CharterParseError::Schema { format, message }) => {
            eprintln!("INVALID CHARTER (1 error):");
            eprintln!("  - charter schema mismatch ({format}): {message}");
            return Ok(Err(1));
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to load charter '{}'", path.display()));
        }
    };
    if let Err(err) = validate_charter(&charter) {
        eprintln!("INVALID CHARTER ({} error(s)):", err.errors().len());
        for e in err.errors() {
            eprintln!("  - {e}");
        }
        return Ok(Err(1));
    }
    Ok(Ok(charter))
}

fn write_text_file(path: &Path, contents: &str, label: &str) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).with_context(|| {
            format!("failed to create output directory '{}'", parent.display())
        })?;
    }
    fs::write(path, contents)
        .with_context(|| format!("failed to write {label} '{}'", path.display()))
}

fn handle_assurance_error(err: AssuranceError, context_msg: &str) -> Result<i32> {
    match err {
        AssuranceError::InvalidCharter(c_err) => {
            eprintln!("INVALID CHARTER ({} error(s)):", c_err.errors().len());
            for e in c_err.errors() {
                eprintln!("  - {e}");
            }
            Ok(1)
        }
        other if other.is_validation_or_input_error() => {
            eprintln!("INVALID ASSURANCE INPUT: {other}");
            Ok(1)
        }
        other => Err(other).with_context(|| context_msg.to_string()),
    }
}

fn is_disallowed_schedule_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{0085}' | '\u{2028}' | '\u{2029}')
}

fn sanitize_comment_field(value: &str) -> String {
    value
        .chars()
        .map(|c| if is_disallowed_schedule_char(c) { ' ' } else { c })
        .collect()
}

fn validate_schedule_path(flag: &str, path: &Path) -> std::result::Result<String, String> {
    let raw = path.display().to_string();
    if raw.chars().any(is_disallowed_schedule_char) {
        return Err(format!(
            "invalid {flag} path: path must not contain control or line-separator characters"
        ));
    }
    if raw.contains("${{") {
        return Err(format!(
            "invalid {flag} path: path must not contain GitHub Actions expression syntax '${{{{'"
        ));
    }
    Ok(raw)
}

fn posix_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn escape_crontab_command(cmd: &str) -> String {
    cmd.replace('%', "\\%")
}

/// Dispatch `geo assurance ...`.
pub(crate) fn run_assurance(cmd: AssuranceCmd) -> Result<i32> {
    match cmd {
        AssuranceCmd::Drift {
            charter: charter_path,
            baseline: baseline_path,
            current: current_path,
            shadow: shadow_path,
            min_samples,
            out,
            json,
        } => {
            let charter = match load_validated_charter(&charter_path)? {
                Ok(c) => c,
                Err(code) => return Ok(code),
            };
            let baseline = load_observation_window_file(&baseline_path).with_context(|| {
                format!(
                    "failed to load baseline window '{}'",
                    baseline_path.display()
                )
            })?;
            let current = load_observation_window_file(&current_path).with_context(|| {
                format!("failed to load current window '{}'", current_path.display())
            })?;
            let shadow = match shadow_path.as_deref() {
                Some(p) => Some(load_observation_window_file(p).with_context(|| {
                    format!("failed to load shadow window '{}'", p.display())
                })?),
                None => None,
            };

            let report = match evaluate_production_drift(
                &charter,
                &baseline,
                &current,
                shadow.as_ref(),
                min_samples,
            ) {
                Ok(r) => r,
                Err(err) => return handle_assurance_error(err, "failed to evaluate production drift"),
            };

            if let Some(html_path) = out.as_deref() {
                let html = render_drift_html(&charter, &report);
                write_text_file(html_path, &html, "drift report HTML")?;
                if json {
                    eprintln!("Saved drift report HTML to {}", html_path.display());
                }
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", format_drift_text(&report));
                if let Some(html_path) = out.as_deref() {
                    println!("\nSaved drift report HTML to {}", html_path.display());
                }
            }
            Ok(0)
        }

        AssuranceCmd::IncidentLoop {
            charter: charter_path,
            permission: permission_path,
            incidents: incidents_path,
            out_regressions,
            now,
            json,
        } => {
            let charter = match load_validated_charter(&charter_path)? {
                Ok(c) => c,
                Err(code) => return Ok(code),
            };
            let permission = load_permission_file(&permission_path).with_context(|| {
                format!(
                    "failed to load permission manifest '{}'",
                    permission_path.display()
                )
            })?;
            let items = load_incident_batch_file(&incidents_path).with_context(|| {
                format!(
                    "failed to load incident batch '{}'",
                    incidents_path.display()
                )
            })?;
            let now_iso = now.unwrap_or_else(current_utc_iso8601);

            let report = match run_incident_regression_loop(
                &charter,
                &permission,
                &items,
                &out_regressions,
                &now_iso,
            ) {
                Ok(r) => r,
                Err(err) => {
                    return handle_assurance_error(
                        err,
                        "failed to run incident-to-regression loop",
                    );
                }
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", format_incident_loop_text(&report));
            }
            Ok(0)
        }

        AssuranceCmd::Report {
            charter: charter_path,
            bench: bench_path,
            prev_bench: prev_bench_path,
            drift: drift_path,
            incidents: incidents_path,
            monthly_volume,
            reviewer_capacity,
            escalation_rate,
            permissions,
            now,
            out,
            json,
        } => {
            if let Some(r) = escalation_rate
                && (!r.is_finite() || !(0.0..=1.0).contains(&r))
            {
                eprintln!(
                    "INVALID ASSURANCE INPUT: invalid --escalation-rate ({r}): pass a fraction between 0.0 and 1.0, e.g. 0.30 for 30%"
                );
                return Ok(1);
            }

            let charter = match load_validated_charter(&charter_path)? {
                Ok(c) => c,
                Err(code) => return Ok(code),
            };
            let bench = load_bench_report_file(&bench_path).with_context(|| {
                format!("failed to load bench report '{}'", bench_path.display())
            })?;
            let prev_bench = match prev_bench_path.as_deref() {
                Some(p) => Some(load_bench_report_file(p).with_context(|| {
                    format!("failed to load previous bench report '{}'", p.display())
                })?),
                None => None,
            };
            let drift = match drift_path.as_deref() {
                Some(p) => match load_drift_report_file(p) {
                    Ok(d) => Some(d),
                    Err(err) => {
                        return handle_assurance_error(
                            err,
                            &format!("failed to load drift report '{}'", p.display()),
                        );
                    }
                },
                None => None,
            };
            let incident_loop = match incidents_path.as_deref() {
                Some(p) => match load_incident_loop_report_file(p) {
                    Ok(il) => Some(il),
                    Err(err) => {
                        return handle_assurance_error(
                            err,
                            &format!("failed to load incident loop report '{}'", p.display()),
                        );
                    }
                },
                None => None,
            };

            let review_capacity = match (monthly_volume, reviewer_capacity) {
                (Some(vol), Some(cap)) => {
                    let rate = escalation_rate
                        .or_else(|| {
                            drift
                                .as_ref()
                                .filter(|d| d.overall_current.sample_count > 0)
                                .map(|d| d.overall_current.escalation_rate)
                        })
                        .or_else(|| {
                            let target = bench
                                .recommended_candidate_id
                                .as_deref()
                                .and_then(|id| bench.candidates.iter().find(|c| c.id == id))
                                .or_else(|| bench.candidates.first());
                            target.and_then(|c| {
                                (c.tasks_attempted > 0).then(|| {
                                    c.staff_assisted_completions as f64 / c.tasks_attempted as f64
                                })
                            })
                        })
                        .unwrap_or(0.0);
                    match compute_review_capacity_forecast(vol, rate, cap) {
                        Ok(rc) => Some(rc),
                        Err(err) => {
                            return handle_assurance_error(
                                err,
                                "failed to compute review capacity forecast",
                            );
                        }
                    }
                }
                (Some(_), None) | (None, Some(_)) => {
                    eprintln!(
                        "INVALID ASSURANCE INPUT: pass both `--monthly-volume` and `--reviewer-capacity` together to compute a review capacity forecast"
                    );
                    return Ok(1);
                }
                (None, None) => None,
            };

            let mut expiring_policies = Vec::new();
            for perm_path in &permissions {
                let perm = load_permission_file(perm_path).with_context(|| {
                    format!("failed to load permission '{}'", perm_path.display())
                })?;
                if let Some(exp) = perm.expires_at {
                    expiring_policies.push(ExpiringPolicyItem {
                        kind: "permission".into(),
                        identifier: format!("{}/{}", perm.tenant_id, perm.workflow_id),
                        expires_at: exp,
                        note: format!(
                            "Granted by {} (replay={}, revoked={})",
                            perm.granted_by, perm.grants.replay, perm.revoked
                        ),
                    });
                }
            }

            let generated_at = now.unwrap_or_else(current_utc_iso8601);
            let report = match build_weekly_assurance_report(
                &charter,
                &bench,
                prev_bench.as_ref(),
                drift.as_ref(),
                incident_loop.as_ref(),
                review_capacity,
                expiring_policies,
                &generated_at,
            ) {
                Ok(r) => r,
                Err(err) => {
                    return handle_assurance_error(err, "failed to build weekly assurance report");
                }
            };

            if let Some(html_path) = out.as_deref() {
                let html = render_weekly_assurance_html(&charter, &report);
                write_text_file(html_path, &html, "weekly assurance report HTML")?;
                if json {
                    eprintln!("Saved weekly assurance report HTML to {}", html_path.display());
                }
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", format_weekly_assurance_text(&report));
                if let Some(html_path) = out.as_deref() {
                    println!(
                        "\nSaved weekly assurance report HTML to {}",
                        html_path.display()
                    );
                }
            }
            Ok(0)
        }

        AssuranceCmd::Schedule {
            charter: charter_path,
            candidates: candidates_path,
            cadence,
            baseline,
            format,
            out,
        } => {
            let charter_raw = match validate_schedule_path("--charter", &charter_path) {
                Ok(s) => s,
                Err(msg) => {
                    eprintln!("INVALID ASSURANCE INPUT: {msg}");
                    return Ok(1);
                }
            };
            let candidates_raw = match validate_schedule_path("--candidates", &candidates_path) {
                Ok(s) => s,
                Err(msg) => {
                    eprintln!("INVALID ASSURANCE INPUT: {msg}");
                    return Ok(1);
                }
            };
            let baseline_raw = match baseline.as_deref() {
                Some(b) => match validate_schedule_path("--baseline", b) {
                    Ok(s) => Some(s),
                    Err(msg) => {
                        eprintln!("INVALID ASSURANCE INPUT: {msg}");
                        return Ok(1);
                    }
                },
                None => None,
            };

            let charter = match load_validated_charter(&charter_path)? {
                Ok(c) => c,
                Err(code) => return Ok(code),
            };
            let cron_expr = match cadence.as_str() {
                "daily" => "0 6 * * *",
                "weekly" => "0 6 * * 1",
                "monthly" => "0 6 1 * *",
                _ => unreachable!("clap validated cadence"),
            };

            let charter_q = posix_single_quote(&charter_raw);
            let candidates_q = posix_single_quote(&candidates_raw);
            let baseline_q = baseline_raw.as_deref().map(posix_single_quote);
            let baseline_flag = baseline_q
                .as_deref()
                .map(|b| format!(" --baseline {b}"))
                .unwrap_or_default();
            let prev_bench_flag = baseline_q
                .as_deref()
                .map(|b| format!(" --prev-bench {b}"))
                .unwrap_or_default();

            let safe_charter_id = sanitize_comment_field(&charter.id);
            let safe_owner_role = sanitize_comment_field(&charter.owner.role);
            let safe_owner_contact = sanitize_comment_field(&charter.owner.contact);

            let cli_version = env!("CARGO_PKG_VERSION");
            let generated = if format == "cron" {
                let cron_cmd = escape_crontab_command(&format!(
                    "geo charter validate {charter_q} && geo bench {charter_q} --candidates {candidates_q}{baseline_flag} --out assurance-bench.html --json > assurance-bench.json && geo assurance report --charter {charter_q} --bench assurance-bench.json{prev_bench_flag} --out weekly-assurance.html --json > weekly-assurance.json"
                ));
                format!(
                    "# Geometer Continuous Agent Assurance ({cadence}) for charter '{safe_charter_id}' ({})\n\
                     # Accountable owner: {safe_owner_role} ({safe_owner_contact})\n\
                     # Generated by geo v{cli_version}; re-runs benchmark & weekly assurance synthesis only; never auto-deploys or auto-promotes.\n\
                     {cron_expr} {cron_cmd}\n",
                    charter.digest(),
                )
            } else {
                format!(
                    "# Geometer Continuous Agent Assurance ({cadence}) for charter '{safe_charter_id}'\n\
                     # Charter digest: {}\n\
                     # Accountable owner: {safe_owner_role} ({safe_owner_contact})\n\
                     # Produces reproducible benchmark and weekly assurance reports for human review; never auto-promotes.\n\
                     name: Geometer Continuous Assurance ({cadence})\n\
                     on:\n\
                     \x20 schedule:\n\
                     \x20   - cron: \"{cron_expr}\"\n\
                     \x20 workflow_dispatch: {{}}\n\
                     \n\
                     jobs:\n\
                     \x20 assurance:\n\
                     \x20   runs-on: ubuntu-latest\n\
                     \x20   steps:\n\
                     \x20     - name: Checkout repository\n\
                     \x20       uses: actions/checkout@v4\n\
                     \x20     - name: Set up Node.js\n\
                     \x20       uses: actions/setup-node@v4\n\
                     \x20       with:\n\
                     \x20         node-version: \"22\"\n\
                     \x20     - name: Install pinned Geometer CLI\n\
                     \x20       run: npm install -g @geometer/cli@{cli_version}\n\
                     \x20     - name: Validate Charter\n\
                     \x20       run: |\n\
                     \x20         geo charter validate {charter_q}\n\
                     \x20     - name: Run reproducible benchmark\n\
                     \x20       run: |\n\
                     \x20         geo bench {charter_q} \\\n\
                     \x20           --candidates {candidates_q}{baseline_flag} \\\n\
                     \x20           --out assurance-bench.html \\\n\
                     \x20           --json > assurance-bench.json\n\
                     \x20     - name: Build assurance report\n\
                     \x20       run: |\n\
                     \x20         geo assurance report \\\n\
                     \x20           --charter {charter_q} \\\n\
                     \x20           --bench assurance-bench.json{prev_bench_flag} \\\n\
                     \x20           --out weekly-assurance.html \\\n\
                     \x20           --json > weekly-assurance.json\n\
                     \x20     - name: Upload assurance artifacts\n\
                     \x20       uses: actions/upload-artifact@v4\n\
                     \x20       with:\n\
                     \x20         name: geometer-assurance-{cadence}\n\
                     \x20         path: |\n\
                     \x20           assurance-bench.json\n\
                     \x20           assurance-bench.html\n\
                     \x20           weekly-assurance.json\n\
                     \x20           weekly-assurance.html\n",
                    charter.digest(),
                )
            };

            if let Some(out_path) = out.as_deref() {
                write_text_file(out_path, &generated, "assurance schedule")?;
                println!(
                    "Wrote {cadence} {format} continuous assurance schedule to {}",
                    out_path.display()
                );
            } else {
                print!("{generated}");
            }
            Ok(0)
        }
    }
}
