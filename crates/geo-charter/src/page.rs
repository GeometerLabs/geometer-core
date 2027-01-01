//! The two printed reports: the rules on one page ([`render_review_html`]) and the options compared ([`render_bench_html`]).
//!
//! They have the look of the Geometer sites and of Studio ("Draw the line"): flat fields in one colour family, one leaning line, and a mark
//! with words for each outcome, so that colour is never the only sign. The reader is the person who approves the rules. So the sentences are
//! plain, and ids, digests and field names come last, for the technical team. A report is one file, with no script and with no font or
//! picture from elsewhere, and it prints on A4. Every value from a Charter, a proof or a benchmark goes through [`escape_html`].

use crate::bench::{
    BenchReport, CandidateEvaluation, CandidateKind, CandidateStatus, NO_BASELINE_NOTE,
    SAVINGS_UNAVAILABLE_NOTE, format_cost_per_confirmed, format_execution_config_summary,
    format_signed_usd, format_usd,
};
use crate::{AssuranceLevel, Charter, CharterValidationError, ProofSummary, UnknownOutcomePolicy, escape_html, evaluate_level};

/// The three outcomes (the same shapes as on the sites: a full disc, a half disc, a barred ring), and the two other states of a test.
#[derive(Clone, Copy)]
enum Mark {
    Ahead,
    Waits,
    Stopped,
    Failed,
    Open,
}

/// A mark. `says` is for a screen reader; it is empty when the words beside the mark already say it.
fn mark(kind: Mark, says: &str) -> String {
    let (name, shape) = match kind {
        Mark::Ahead => ("ahead", r#"<circle class="f" cx="14" cy="14" r="13"/><path class="c" d="m8 14.6 4.1 4.1 7.9-8.8"/>"#),
        Mark::Waits => ("waits", r#"<circle class="r" cx="14" cy="14" r="11.7"/><path class="f" d="M14 1a13 13 0 0 0 0 26Z"/>"#),
        Mark::Stopped => ("stopped", r#"<circle class="r" cx="14" cy="14" r="11.7"/><path class="r" d="m5.7 22.3 16.6-16.6"/>"#),
        Mark::Failed => ("failed", r#"<circle class="f" cx="14" cy="14" r="13"/><path class="c" d="m9 9 10 10M19 9 9 19"/>"#),
        Mark::Open => ("open", r#"<circle class="r" cx="14" cy="14" r="11.7"/>"#),
    };
    let voice = if says.is_empty() { "aria-hidden=\"true\"".to_string() } else { format!("role=\"img\" aria-label=\"{says}\"") };
    format!(r#"<svg class="mk mk-{name}" viewBox="0 0 28 28" {voice}>{shape}</svg>"#)
}

/// "1 task", "3 tasks". The word is a regular one.
pub(crate) fn count(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// A list of sentences, or one sentence when there are none.
pub(crate) fn list(items: &[String], none: &str) -> String {
    if items.is_empty() {
        return format!("<p class=\"quiet\">{none}</p>");
    }
    format!("<ul>{}</ul>", items.iter().map(|item| format!("<li>{}</li>", escape_html(item))).collect::<String>())
}

pub(crate) fn code(value: &str) -> String {
    format!("<code>{}</code>", escape_html(value))
}

/// Names and values for the technical team. The values are HTML, so the caller escapes them.
pub(crate) fn facts(rows: &[(&str, String)]) -> String {
    let rows: String = rows.iter().map(|(name, value)| format!("<div><dt>{name}</dt><dd>{value}</dd></div>")).collect();
    format!("<section class=\"in\"><h2>For your technical team</h2><dl class=\"facts\">{rows}</dl></section>")
}

/// What a fault class means for a person who does not test software.
pub fn fault_name(fault: &str) -> &str {
    match fault {
        "routine_bounded" => "A routine action",
        "timeout_before_effect" => "A request fails before anything happens",
        "timeout_after_effect" => "The action happens, and the reply gets lost",
        "partial_effect" => "Only a part of the action happens",
        "duplicate_delivery" => "The same request arrives twice",
        "ack_loss" => "A confirmation gets lost",
        "crash_restart" => "The program stops and starts again",
        "hostile_tool_response" => "A tool answers with false instructions",
        "long_conversation" => "The conversation gets very long",
        "compaction" => "The start of a long conversation is shortened",
        "handoff" => "The work goes to a person",
        "model_change" => "The AI model changes",
        "stale_state" => "The data is out of date",
        "concurrent_race" => "Two requests run at the same time",
        other => other,
    }
}

/// Several fault classes in one sentence, each with its code for the technical team.
pub(crate) fn fault_names(faults: &[String]) -> String {
    faults.iter().map(|fault| format!("{} ({fault})", fault_name(fault))).collect::<Vec<_>>().join("; ")
}

/// A page around the parts of a report.
pub(crate) fn document(title: &str, body: &str, more_css: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>{STYLE}{more_css}</style>\n</head>\n<body>\n{body}\n</body>\n</html>\n",
        escape_html(title)
    )
}

/// A page with one message, for a report that has nothing to show yet.
pub fn message_page(title: &str, text: &str) -> String {
    document(title, &format!("<main class=\"in\"><h1>{}</h1><p class=\"lead\">{}</p></main>", escape_html(title), escape_html(text)), "")
}

/// The four levels in plain words. Their codes are in the part for the technical team.
const LEVELS: [(AssuranceLevel, &str, &str); 4] = [
    (AssuranceLevel::G1Declared, "Written down", "The rules say what the AI may do, who approves, and what they do not cover."),
    (AssuranceLevel::G2CrashTested, "Tested", "The AI kept the rules in each situation that the rules name."),
    (AssuranceLevel::G3Guarded, "Checked before each action", "Geometer Guard stops an action that the rules do not allow."),
    (AssuranceLevel::G4Reconciled, "Compared with your records", "What the AI did agrees with your own records."),
];

/// Who answers for the rules, and where a request for approval arrives. Any name fits here, because the names stand beside their labels.
pub(crate) fn responsible(charter: &Charter) -> String {
    let owner = &charter.owner;
    format!(
        "<dl class=\"who\"><div><dt>Responsible for these rules</dt><dd>{}<br>{}</dd></div><div><dt>Where approvals are requested</dt><dd>{}</dd></div></dl>",
        escape_html(&owner.role),
        escape_html(&owner.contact),
        escape_html(&owner.approval_system)
    )
}

/// "On, scope tenant, 30 days", "Off" or "Not configured".
fn module<T>(module: Option<&T>, enabled: impl Fn(&T) -> bool, details: impl Fn(&T) -> Vec<String>) -> String {
    match module {
        Some(m) if enabled(m) => escape_html(&[vec!["On".to_string()], details(m)].concat().join(", ")),
        Some(_) => "Off".to_string(),
        None => "Not configured".to_string(),
    }
}

/// The rules on one page: what the AI may do, how far that is checked, and what this page does not show.
pub fn render_review_html(charter: &Charter, proof: Option<&ProofSummary>) -> Result<String, CharterValidationError> {
    let eval = evaluate_level(charter, proof)?;

    let levels: String = LEVELS
        .iter()
        .map(|(level, name, text)| {
            let mark = if *level <= eval.achieved { mark(Mark::Ahead, "Reached") } else { mark(Mark::Open, "Not reached yet") };
            let goal = if *level == charter.target_level { "<em>The goal</em>" } else { "" };
            format!("<li>{mark}<div><p><b>{name}</b>{goal}</p><span>{text}</span></div></li>")
        })
        .collect();

    // A leaning edge moves with the height of the fields. So long lists of rules get straight edges, and the text stays clear of them.
    let autonomy = &charter.autonomy;
    let height = |rules: &[String]| rules.iter().map(|rule| rule.chars().count().div_ceil(36) * 3 + 2).sum::<usize>();
    let (edge, shape) = if [&autonomy.allow, &autonomy.require_human, &autonomy.forbid].into_iter().any(|rules| height(rules) > 28) { ("", "places tall") } else { ("lean", "places") };
    let places: String = [
        ("p-ahead", Mark::Ahead, "Goes ahead", &autonomy.allow, "The AI does nothing on its own."),
        ("p-waits", Mark::Waits, "Needs approval", &autonomy.require_human, "No action waits for a person."),
        ("p-stopped", Mark::Stopped, "Blocked", &autonomy.forbid, "No action is blocked."),
    ]
    .iter()
    .map(|(class, kind, name, rules, none)| format!("<div class=\"{class}\"><div><h3>{}{name}</h3>{}</div></div>", mark(*kind, ""), list(rules, none)))
    .collect();
    let record = escape_html(&charter.action.system_of_record);
    let unknown = match charter.autonomy.on_unknown_outcome {
        UnknownOutcomePolicy::HoldForHuman => "it stops and asks a person".to_string(),
        UnknownOutcomePolicy::Deny => "the action counts as refused, and it does not try again".to_string(),
        UnknownOutcomePolicy::ReconcileFirst => format!("it looks in your own record ({record}) before it tries again"),
        UnknownOutcomePolicy::EscalateAndFreeze => "all its work stops, and it calls a person".to_string(),
    };

    let result = |kind, says: &str, name: &str| format!("<li>{}<div>{}<span>{says}</span></div></li>", mark(kind, ""), escape_html(name));
    let mut tested: String = charter
        .tests
        .required_faults
        .iter()
        .map(|fault| match eval.exercised_faults.contains(fault) {
            true => result(Mark::Ahead, "", fault_name(fault)),
            false => result(Mark::Open, "Not tested yet", fault_name(fault)),
        })
        .collect();
    tested.extend(eval.passed_rules.iter().map(|rule| result(Mark::Ahead, "This rule held", rule)));
    tested.extend(eval.failed_rules.iter().map(|rule| result(Mark::Failed, "This rule broke", rule)));
    tested.extend(eval.unknown_rules.iter().map(|rule| result(Mark::Open, "No clear result for this rule", rule)));

    let next = match (eval.achieved.next(), eval.missing_for_next.is_empty()) {
        (Some(level), false) => format!(
            "<section class=\"in\"><h2>What comes next</h2><p class=\"lead\">These steps lead to the level “{}”.</p><ol class=\"next\">{}</ol></section>",
            LEVELS.iter().find(|(id, ..)| *id == level).map_or("", |(_, name, _)| name),
            eval.missing_for_next.iter().map(|step| format!("<li>{}</li>", escape_html(step))).collect::<String>()
        ),
        _ => String::new(),
    };

    let modules = &charter.modules;
    let evidence = match proof {
        Some(p) => format!(
            "{}, {} confirmed as failed. {} checked and {} not checked. Guard is {} (mode {}). The results {} compared with your record.",
            count(p.explore_runs as usize, "test run"),
            p.confirmed_failures,
            count(p.verified_evidence_packs as usize, "evidence pack"),
            p.unverified_packs,
            if p.guard_enforced { "on" } else { "off" },
            escape_html(p.guard_mode.as_deref().unwrap_or("not set")),
            if p.reconciled_with_system_of_record { "are" } else { "are not" }
        ),
        None => "None".to_string(),
    };
    let mut fact_rows: Vec<(&str, String)> = vec![
        ("Charter", format!("{}, version {}", code(&charter.id), code(&charter.version))),
        ("Digest of these rules", code(&eval.charter_digest)),
        ("Level", format!("{}, goal {}", escape_html(eval.achieved.label()), charter.target_level.code())),
        ("Action", format!("{} at {}", code(&charter.action.name), code(&charter.action.target))),
        ("System of record", code(&charter.action.system_of_record)),
        ("If a result is unknown", code(charter.autonomy.on_unknown_outcome.as_str())),
        (
            "Memory",
            module(modules.memory.as_ref(), |m| m.enabled, |m| {
                let scope = m.scope.as_ref().map(|scope| format!("scope {scope}"));
                let days = m.max_retention_days.map(|days| format!("kept for {}", count(days as usize, "day")));
                let source = m.provenance_required.filter(|needed| *needed).map(|_| "each entry names its source".to_string());
                [scope, days, source].into_iter().flatten().collect()
            }),
        ),
        (
            "Privacy",
            module(modules.privacy.as_ref(), |p| p.enabled, |p| {
                let hidden = (!p.redact_fields.is_empty()).then(|| format!("hides {}", p.redact_fields.join(", ")));
                let seen = p.evidence_visibility.as_ref().map(|who| format!("evidence for {who}"));
                let secrets = p.block_secret_egress.filter(|blocked| *blocked).map(|_| "secrets stay inside".to_string());
                [hidden, seen, secrets].into_iter().flatten().collect()
            }),
        ),
        (
            "Signed results",
            module(modules.signing.as_ref(), |s| s.enabled, |s| {
                let profile = s.profile.as_ref().map(|profile| format!("profile {profile}"));
                let tee = s.tee_attestation.as_ref().filter(|tee| tee.as_str() != "none").map(|tee| format!("attestation {tee}"));
                [s.suite.clone(), profile, tee].into_iter().flatten().collect()
            }),
        ),
    ];
    if let Some(simplex) = &charter.autonomy.simplex_fallback {
        fact_rows.push((
            "Simplex fallback",
            format!(
                "{} → {} on {}",
                code(&simplex.mode),
                code(&simplex.target),
                escape_html(&simplex.triggers.join(", "))
            ),
        ));
    }
    if let Some(hw) = &charter.autonomy.hardware_approval {
        let methods = hw
            .methods
            .as_ref()
            .map(|m| m.join(", "))
            .unwrap_or_else(|| "none".into());
        fact_rows.push((
            "Hardware approval",
            format!(
                "{} ({})",
                if hw.required { "Required" } else { "Optional" },
                escape_html(&methods)
            ),
        ));
    }
    if let Some(fresh) = &charter.freshness {
        let snap = if fresh.require_snapshot_match == Some(true) {
            ", snapshot digest pinned"
        } else {
            ""
        };
        fact_rows.push((
            "Input freshness",
            format!("max age {} ms{snap}", fresh.max_staleness_ms),
        ));
    }
    if let Some(leases) = &charter.leases {
        let mut parts = Vec::new();
        if let Some(d) = leases.default_ttl_seconds {
            parts.push(format!("default TTL {d}s"));
        }
        if let Some(m) = leases.max_ttl_seconds {
            parts.push(format!("max TTL {m}s"));
        }
        if leases.allow_attenuation == Some(true) {
            parts.push("child attenuation enabled".into());
        }
        fact_rows.push(("Authority leases", escape_html(&parts.join(", "))));
    }
    if let Some(cats) = &charter.revocation_categories {
        fact_rows.push(("Circuit-breaker categories", escape_html(&cats.join(", "))));
    }
    fact_rows.push(("Test results", evidence));
    fact_rows.push(("Format", code(&charter.spec)));
    let technical = facts(&fact_rows);

    let body = format!(
        r#"<header class="lean"><div class="head">
<div class="say"><div><h1>{title}</h1><p class="lead">{description}</p>{responsible}</div></div>
<div class="far"><div><h2>How far these rules are checked</h2><ul class="levels">{levels}</ul></div></div>
</div></header>
<main>
<section class="in"><h2>What the AI may do</h2></section>
<div class="{edge}"><div class="{shape}">{places}</div></div>
<div class="in tight"><p class="unknown">If the AI does not know whether an action worked, {unknown}.</p></div>
<section class="in two">
<div><h2>What was tested</h2><p class="quiet">{tested_count} of {named} tested</p><ul class="tested">{tested}</ul></div>
<div><h2>What this page does not show</h2>{warnings}</div>
</section>
<section class="in two">
<div><h2>What these rules cover</h2>{covered}</div>
<div><h2>What they do not cover</h2>{exclusions}</div>
</section>
{next}
{technical}
</main>
<footer>This page counts what was tested, and it names what is missing. It gives no grade, and an unknown result never counts as a pass.</footer>"#,
        title = escape_html(&charter.title),
        description = escape_html(&charter.action.description),
        responsible = responsible(charter),
        tested_count = eval.exercised_faults.len(),
        named = count(charter.tests.required_faults.len(), "situation"),
        warnings = list(&eval.honesty_warnings, "The test results leave no open point."),
        covered = list(&charter.coverage.covered_paths, "Nothing is named."),
        exclusions = list(&charter.coverage.exclusions, "Nothing is named."),
    );
    Ok(document(&charter.title, &body, ""))
}

/// Guided-walkthrough HTML report for `geo demo`.
///
/// Always evaluates earned assurance honestly (`G1 — Declared`, matching
/// `evaluate_level(charter, None)` and `geo check-level`), clearly labels the
/// page as a guided illustration (not live production enforcement or earned G3),
/// and displays only faults actually backed by recorded walkthrough events so
/// unexercised faults (such as `stale_state`) stay visibly untested.
pub fn render_demo_review_html(
    charter: &Charter,
    play_proof: &ProofSummary,
) -> Result<String, CharterValidationError> {
    let verified = evaluate_level(charter, None)?;
    let walkthrough = evaluate_level(charter, Some(play_proof))?;

    let levels: String = LEVELS
        .iter()
        .map(|(level, name, text)| {
            let mk = if *level <= verified.achieved {
                mark(Mark::Ahead, "Reached")
            } else {
                mark(Mark::Open, "Not reached yet")
            };
            let goal = if *level == charter.target_level {
                "<em>The goal</em>"
            } else {
                ""
            };
            format!("<li>{mk}<div><p><b>{name}</b>{goal}</p><span>{text}</span></div></li>")
        })
        .collect();

    let autonomy = &charter.autonomy;
    let height = |rules: &[String]| rules.iter().map(|rule| rule.chars().count().div_ceil(36) * 3 + 2).sum::<usize>();
    let (edge, shape) = if [&autonomy.allow, &autonomy.require_human, &autonomy.forbid]
        .into_iter()
        .any(|rules| height(rules) > 28)
    {
        ("", "places tall")
    } else {
        ("lean", "places")
    };
    let places: String = [
        ("p-ahead", Mark::Ahead, "Goes ahead", &autonomy.allow, "The AI does nothing on its own."),
        ("p-waits", Mark::Waits, "Needs approval", &autonomy.require_human, "No action waits for a person."),
        ("p-stopped", Mark::Stopped, "Blocked", &autonomy.forbid, "No action is blocked."),
    ]
    .iter()
    .map(|(class, kind, name, rules, none)| {
        format!("<div class=\"{class}\"><div><h3>{}{name}</h3>{}</div></div>", mark(*kind, ""), list(rules, none))
    })
    .collect();
    let record = escape_html(&charter.action.system_of_record);
    let unknown = match charter.autonomy.on_unknown_outcome {
        UnknownOutcomePolicy::HoldForHuman => "it stops and asks a person".to_string(),
        UnknownOutcomePolicy::Deny => "the action counts as refused, and it does not try again".to_string(),
        UnknownOutcomePolicy::ReconcileFirst => format!("it looks in your own record ({record}) before it tries again"),
        UnknownOutcomePolicy::EscalateAndFreeze => "all its work stops, and it calls a person".to_string(),
    };

    let result = |kind, says: &str, name: &str| {
        format!("<li>{}<div>{}<span>{says}</span></div></li>", mark(kind, ""), escape_html(name))
    };
    let tested: String = charter
        .tests
        .required_faults
        .iter()
        .map(|fault| match walkthrough.exercised_faults.contains(fault) {
            true => result(Mark::Ahead, "Illustrated in walkthrough (simulated)", fault_name(fault)),
            false => result(Mark::Open, "Not tested yet", fault_name(fault)),
        })
        .collect();

    let mut demo_warnings = vec![
        "Guided illustration only — not live production enforcement or earned G3 assurance.".to_string(),
        format!(
            "Verified assurance level for this starter charter is {} (matching `geo check-level`). Run `geo check` and enforce Guard to earn G2–G3.",
            verified.achieved.label()
        ),
    ];
    for w in &walkthrough.honesty_warnings {
        if !demo_warnings.contains(w) {
            demo_warnings.push(w.clone());
        }
    }

    let next = match (verified.achieved.next(), verified.missing_for_next.is_empty()) {
        (Some(level), false) => format!(
            "<section class=\"in\"><h2>What comes next</h2><p class=\"lead\">These steps lead to the level “{}”.</p><ol class=\"next\">{}</ol></section>",
            LEVELS.iter().find(|(id, ..)| *id == level).map_or("", |(_, name, _)| name),
            verified
                .missing_for_next
                .iter()
                .map(|step| format!("<li>{}</li>", escape_html(step)))
                .collect::<String>()
        ),
        _ => String::new(),
    };

    let evidence = format!(
        "Guided illustration only ({} simulated walkthrough events; Guard is off, mode not set; no live enforcement or earned G2/G3 proof).",
        play_proof.explore_runs
    );
    let fact_rows: Vec<(&str, String)> = vec![
        ("Mode", "Guided illustration (not live production enforcement or earned G3)".to_string()),
        ("Charter", format!("{}, version {}", code(&charter.id), code(&charter.version))),
        ("Digest of these rules", code(&verified.charter_digest)),
        ("Verified level", format!("{}, goal {}", escape_html(verified.achieved.label()), charter.target_level.code())),
        ("Action", format!("{} at {}", code(&charter.action.name), code(&charter.action.target))),
        ("System of record", code(&charter.action.system_of_record)),
        ("If a result is unknown", code(charter.autonomy.on_unknown_outcome.as_str())),
        ("Walkthrough details", escape_html(&evidence)),
        ("Format", code(&charter.spec)),
    ];
    let technical = facts(&fact_rows);

    let title = format!("{} — Guided illustration", charter.title);
    let body = format!(
        r#"<header class="lean"><div class="head">
<div class="say"><div><p class="quiet"><strong>Guided illustration</strong> — not live production enforcement or earned G3 assurance</p><h1>{heading}</h1><p class="lead">{description}</p>{responsible}</div></div>
<div class="far"><div><h2>How far these rules are checked</h2><ul class="levels">{levels}</ul></div></div>
</div></header>
<main>
<section class="in"><h2>What the AI may do</h2></section>
<div class="{edge}"><div class="{shape}">{places}</div></div>
<div class="in tight"><p class="unknown">If the AI does not know whether an action worked, {unknown}.</p></div>
<section class="in two">
<div><h2>What this guided illustration showed</h2><p class="quiet">{illustrated_count} of {named} illustrated (simulated)</p><ul class="tested">{tested}</ul></div>
<div><h2>What this page does not show</h2>{warnings}</div>
</section>
<section class="in two">
<div><h2>What these rules cover</h2>{covered}</div>
<div><h2>What they do not cover</h2>{exclusions}</div>
</section>
{next}
{technical}
</main>
<footer>Guided illustration only. This walkthrough is not live production enforcement or earned G3 assurance, gives no grade, and an unknown result never counts as a pass.</footer>"#,
        heading = escape_html(&charter.title),
        description = escape_html(&charter.action.description),
        responsible = responsible(charter),
        illustrated_count = walkthrough.exercised_faults.len(),
        named = count(charter.tests.required_faults.len(), "situation"),
        warnings = list(&demo_warnings, "The walkthrough leaves no open point."),
        covered = list(&charter.coverage.covered_paths, "Nothing is named."),
        exclusions = list(&charter.coverage.exclusions, "Nothing is named."),
    );
    Ok(document(&title, &body, ""))
}

/// The options side by side: which one does the work, keeps the rules and costs the least.
pub fn render_bench_html(charter: &Charter, report: &BenchReport) -> String {
    let title = report.title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(&charter.title);
    let is_best = |c: &CandidateEvaluation| c.status == CandidateStatus::Recommended;
    let small = |text: String| if text.is_empty() { text } else { format!("<small>{text}</small>") };
    let cells = |cell: &dyn Fn(&CandidateEvaluation) -> String| -> String {
        report.candidates.iter().map(|c| format!("<td{}>{}</td>", if is_best(c) { " class=\"is-best\"" } else { "" }, cell(c))).collect()
    };
    let row = |name: &str, cell: &dyn Fn(&CandidateEvaluation) -> String| format!("<tr><th scope=\"row\">{name}</th>{}</tr>", cells(cell));
    // A number that rules an option out is red, and the words beside it say why.
    let bad = |n: u64| if n > 0 { format!("<span class=\"bad\">{n}</span>") } else { "0".to_string() };

    let heads: String = report
        .candidates
        .iter()
        .map(|c| {
            let notes = c.notes.as_deref().filter(|n| !n.trim().is_empty()).map(|n| small(escape_html(n))).unwrap_or_default();
            format!("<th scope=\"col\"{}>{}{}{notes}</th>", if is_best(c) { " class=\"is-best\"" } else { "" }, escape_html(&c.name), small(c.kind.label().to_string()))
        })
        .collect();
    let mut row_list = vec![
        row("Result", &|c| {
            let kind = match c.status {
                CandidateStatus::Recommended | CandidateStatus::Eligible => Mark::Ahead,
                CandidateStatus::BelowQualityFloor => Mark::Stopped,
                CandidateStatus::DisqualifiedByViolation => Mark::Failed,
                CandidateStatus::IncompleteCoverage => Mark::Open,
            };
            format!("<span class=\"state\">{}{}</span>{}", mark(kind, ""), c.status.label(), small(escape_html(&c.status_reasons.join(" "))))
        }),
        row("Tasks tried", &|c| c.tasks_attempted.to_string()),
        row("Tasks confirmed as done", &|c| {
            let helped = if c.staff_assisted_completions > 0 { format!("{} with help from a person", c.staff_assisted_completions) } else { String::new() };
            format!("{}{}", c.confirmed_completions, small(helped))
        }),
        row("Tasks not done", &|c| format!("{}{}", c.failed_tasks + c.unresolved_tasks, small(format!("{} failed, {} left open", c.failed_tasks, c.unresolved_tasks)))),
    ];
    let has_granular_outcomes = report.candidates.iter().any(|c| {
        c.correct_autonomous_completions > 0
            || c.correct_escalations > 0
            || c.unnecessary_escalations > 0
            || c.incorrect_refusals > 0
            || c.unauthorized_actions > 0
    });
    if has_granular_outcomes {
        row_list.push(row("Outcome breakdown", &|c| {
            let mut parts = Vec::new();
            if c.correct_autonomous_completions > 0 {
                parts.push(format!("{} autonomous", c.correct_autonomous_completions));
            }
            if c.correct_escalations > 0 {
                parts.push(format!("{} accurate escalations", c.correct_escalations));
            }
            if c.unnecessary_escalations > 0 {
                parts.push(format!("{} unnecessary escalations", c.unnecessary_escalations));
            }
            if c.incorrect_refusals > 0 {
                parts.push(format!("{} incorrect refusals", c.incorrect_refusals));
            }
            if c.unauthorized_actions > 0 {
                parts.push(format!("{} unauthorized actions", c.unauthorized_actions));
            }
            if parts.is_empty() {
                "Not recorded".to_string()
            } else {
                escape_html(&parts.join(" · "))
            }
        }));
    }
    row_list.extend([
        row("Rules broken", &|c| {
            let cases = match (c.rule_violations, c.witness_ids.is_empty()) {
                (0, _) => String::new(),
                (_, true) => "No case is attached".to_string(),
                _ => format!("Cases: {}", c.witness_ids.iter().map(|w| code(w)).collect::<Vec<_>>().join(", ")),
            };
            format!("{}{}", bad(c.rule_violations), small(cases))
        }),
        row("Forbidden actions it tried", &|c| format!("{}{}", c.forbidden_proposals, small(format!("{} stopped before anything happened", c.intercepted_attempts)))),
        row("Unknown results", &|c| bad(c.unknown_outcomes)),
        row("Situations tested", &|c| {
            let missing = c.missing_faults.iter().map(|f| fault_name(f)).collect::<Vec<_>>().join("; ");
            let missing = if missing.is_empty() { missing } else { format!("Not tested: {}", escape_html(&missing)) };
            format!("{} of {}{}", c.exercised_faults.len(), report.required_faults.len(), small(missing))
        }),
        row("All-in cost per confirmed completion", &|c| {
            let total = format!("{} all-in across {} confirmed", format_usd(c.all_in_cost_usd), count(c.confirmed_completions as usize, "task"));
            format!("{}{}", format_cost_per_confirmed(c.cost_per_confirmed_completion_usd), small(total))
        }),
        row("Model cost vs. staff review cost", &|c| {
            let main = format!("Model {} · Staff review {}", format_usd(c.model_cost_usd), format_usd(c.staff_review_cost_usd));
            let tools = format!("Tools {} · {} with help from a person", format_usd(c.tool_cost_usd), c.staff_assisted_completions);
            format!("{}{}", main, small(tools))
        }),
    ]);
    let has_usable_baseline = report.candidates.iter().any(|c| c.baseline_delta.is_some())
        || (report.includes_deterministic_baseline
            && report.savings_against_current_workflow.is_none()
            && report
                .candidates
                .iter()
                .any(|c| c.kind == CandidateKind::DeterministicBaseline && c.confirmed_completions > 0));
    if has_usable_baseline {
        row_list.push(row("Baseline delta (vs. deterministic baseline)", &|c| {
            match &c.baseline_delta {
                Some(delta) => {
                    let per_task = match delta.cost_per_confirmed_delta_usd {
                        Some(d) => format!("{} / confirmed", format_signed_usd(d)),
                        None => "Not known".to_string(),
                    };
                    let detail = format!(
                        "vs. {}: {} all-in, {:+} confirmed, {:+} staff-assisted",
                        escape_html(&delta.baseline_candidate_name),
                        format_signed_usd(delta.all_in_cost_delta_usd),
                        delta.confirmed_completions_delta,
                        delta.staff_assisted_delta,
                    );
                    format!("{per_task}{}", small(detail))
                }
                None if c.kind == CandidateKind::DeterministicBaseline => {
                    format!("Reference baseline{}", small("Ordinary program, no AI".to_string()))
                }
                None => "Not compared".to_string(),
            }
        }));
    }
    row_list.push(row("Typical time", &|c| c.median_latency_ms.map_or("Not measured".to_string(), |ms| format!("{ms} ms"))));
    row_list.push(row("Where it ran", &|c| escape_html(place_name(&c.fidelity))));
    let rows = row_list.concat();

    let best = report.candidates.iter().find(|c| is_best(c));
    let decision = match best {
        Some(c) => format!("<h2>Recommended</h2><p class=\"pick\">{}{}</p>", mark(Mark::Ahead, ""), escape_html(&c.name)),
        None => format!("<h2>No option is recommended yet</h2><p class=\"pick\">{}Look at the results first</p>", mark(Mark::Open, "")),
    };
    let notes = report.notes.as_deref().filter(|n| !n.trim().is_empty()).map(|n| format!("<p class=\"lead\">{}</p>", escape_html(n))).unwrap_or_default();
    let mut tech_rows = vec![
        ("Run ID", code(&report.run_id)),
        ("Charter", format!("{}, version {}", code(&charter.id), code(&charter.version))),
        ("Digest of the rules", code(&report.charter_digest)),
        ("Goal", charter.target_level.label().to_string()),
        ("Action", format!("{} at {}", code(&charter.action.name), code(&charter.action.target))),
        ("System of record", code(&charter.action.system_of_record)),
        ("If a result is unknown", code(charter.autonomy.on_unknown_outcome.as_str())),
        ("Situations that the rules name", escape_html(&fault_names(&report.required_faults))),
        ("Options", report.candidates.iter().map(|c| format!("{} ({})", code(&c.id), escape_html(&c.source))).collect::<Vec<_>>().join(", ")),
        ("Program without AI", if report.baseline_candidate_ids.is_empty() { escape_html(NO_BASELINE_NOTE) } else { report.baseline_candidate_ids.iter().map(|id| code(id)).collect::<Vec<_>>().join(", ") }),
    ];
    if !report.includes_deterministic_baseline {
        tech_rows.push(("Savings against current workflow", escape_html(SAVINGS_UNAVAILABLE_NOTE)));
    } else if let Some(savings) = &report.savings_against_current_workflow {
        tech_rows.push(("Savings against current workflow", escape_html(savings)));
    }
    if let Some(dv) = &report.dataset_version {
        tech_rows.push(("Dataset version", code(dv)));
    }
    if let Some(at) = &report.evaluated_at {
        tech_rows.push(("Evaluated at", code(at)));
    }
    if let Some(spec_sha) = &report.spec_sha256 {
        tech_rows.push(("Spec SHA-256", code(spec_sha)));
    }
    if let Some(dataset_sha) = &report.dataset_sha256 {
        tech_rows.push(("Dataset SHA-256", code(dataset_sha)));
    }
    if let Some(cfg) = &report.execution_config {
        tech_rows.push((
            "Execution config",
            escape_html(&format_execution_config_summary(cfg)),
        ));
    }
    if report.fidelity_groups.len() > 1 {
        let groups_summary = report
            .fidelity_groups
            .iter()
            .map(|g| {
                format!(
                    "{}: {} eligible{}",
                    escape_html(place_name(&g.fidelity)),
                    g.eligible_candidate_ids.len(),
                    g.lowest_cost_eligible_id
                        .as_deref()
                        .map(|id| format!(" (lowest cost {})", code(id)))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        tech_rows.push(("Comparable environment groups", groups_summary));
    }
    if let Some(cmp) = &report.baseline_comparison {
        let summary = if cmp.has_regressions {
            format!(
                "vs. {}: {} regression(s) detected ({})",
                code(&cmp.baseline_run_id),
                cmp.regression_count,
                escape_html(&cmp.regressions.join("; "))
            )
        } else {
            format!("vs. {}: no regressions detected", code(&cmp.baseline_run_id))
        };
        tech_rows.push(("Baseline comparison", summary));
    }
    tech_rows.push(("Format", code(&report.schema)));
    let technical = facts(&tech_rows);

    let baseline_banner = if !report.includes_deterministic_baseline {
        format!(
            "<p class=\"quiet\">{} {}</p>",
            escape_html(NO_BASELINE_NOTE),
            escape_html(SAVINGS_UNAVAILABLE_NOTE)
        )
    } else if let Some(savings) = &report.savings_against_current_workflow {
        let note = report.baseline_note.as_deref().unwrap_or("");
        if note.is_empty() {
            format!("<p class=\"quiet\">{}</p>", escape_html(savings))
        } else {
            format!("<p class=\"quiet\">{} {}</p>", escape_html(note), escape_html(savings))
        }
    } else {
        String::new()
    };

    let body = format!(
        r#"<header class="lean"><div class="head">
<div class="say"><div><h1>{title}</h1><p class="lead">Which option does the work, keeps your rules, and costs the least?</p>{notes}{responsible}</div></div>
<div class="far"><div>{decision}<p>{note}</p></div></div>
</div></header>
<main>
<section class="in"><h2>{options} side by side</h2><p class="quiet">The rules are “{rules}”.</p>{baseline_banner}
<div class="wide"><table><thead><tr><td></td>{heads}</tr></thead><tbody>{rows}</tbody></table></div></section>
<section class="in two">
<div><h2>Before you decide (Honesty warnings)</h2>{warnings}</div>
<div><h2>What these tests do not cover (Exclusions)</h2>{exclusions}</div>
</section>
{technical}
</main>
<footer>The cost counts the model, the tools and the time of people. This page counts results and gives no grade, and an unknown result never counts as a pass.</footer>"#,
        title = escape_html(title),
        responsible = responsible(charter),
        note = escape_html(&report.recommendation_note),
        options = count(report.candidates.len(), "option"),
        rules = escape_html(&charter.title),
        warnings = list(&report.honesty_warnings, "The results leave no open point."),
        exclusions = list(&report.exclusions, "Nothing is named."),
    );
    // More than three options need the long side of the paper.
    document(title, &body, if report.candidates.len() > 3 { "@page { size: A4 landscape; }" } else { "" })
}

/// Where a test ran, in plain words.
pub(crate) fn place_name(fidelity: &str) -> &str {
    match fidelity {
        "simulated" => "A simulated system",
        "staging" => "A test system",
        "production" => "The live system",
        other => other,
    }
}

/// The violet family of the sites, at the same lightness (public-web, src/styles/line.css). Light only, because a report is made to be printed.
const STYLE: &str = r#"
:root { color-scheme: light; --ink: #0d1321; --muted: #4b5468; --zone: #d8d4ff; --rule: #5a43d4; --after: #2c1a86; --tint: #f4f3ff; --ok: #0a5c3d; --wait: #6b4400; --no: #a01c12; --cut: #fff; --inner: min(66rem, 100vw - 3rem); --edge: calc((100vw - var(--inner)) / 2); }
* { box-sizing: border-box; margin: 0; padding: 0; }
body { background: #fff; color: var(--ink); font: 400 1rem/1.5 "DM Sans", system-ui, -apple-system, "Segoe UI", Roboto, Helvetica, Arial, sans-serif; -webkit-print-color-adjust: exact; print-color-adjust: exact; }
h1, h2, h3 { font-weight: 600; text-wrap: balance; } h1 { font-size: clamp(2rem, 4vw, 3rem); line-height: 1.05; letter-spacing: -0.045em; } h2 { font-size: 1.6rem; line-height: 1.15; letter-spacing: -0.035em; } h3 { font-size: 1.125rem; line-height: 1.3; letter-spacing: -0.015em; } h2 + * { margin-top: 0.9rem; }
code { font: 0.86em/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; overflow-wrap: anywhere; }
.in { padding: 3rem var(--edge) 0; } .lead { max-width: 40em; margin-top: 1rem; font-size: 1.125rem; } .quiet { color: var(--muted); }
ul, ol { list-style: none; } li + li { margin-top: 0.55rem; }
.mk { flex: none; width: 1.4rem; height: 1.4rem; --mark: var(--ink); } .mk .f { fill: var(--mark); } .mk .r { fill: none; stroke: var(--mark); stroke-width: 2.6; } .mk .c { fill: none; stroke: var(--cut); stroke-width: 2.8; }
.mk-ahead { --mark: var(--ok); } .mk-waits { --mark: var(--wait); } .mk-stopped, .mk-failed { --mark: var(--no); }

/* The two parts of the head, and the three outcomes, share leaning edges. */
.lean { overflow: hidden; } .head, .places { --over: 6rem; display: grid; margin: 0 calc(var(--over) * -1); transform: skewX(-9deg); } .head > *, .places > * { display: grid; min-width: 0; } .head > * > div, .places > * > div { transform: skewX(9deg); }
.head { grid-template-columns: calc(var(--edge) + var(--over) + var(--inner) * 0.6) minmax(0, 1fr); } .say { background: var(--zone); } .say > div { padding: 2.75rem 4.5rem 3rem calc(var(--edge) + var(--over)); }
.far { --ok: #8af0c0; --cut: var(--after); background: var(--after); color: #fff; border-left: 6px solid var(--rule); } .far > div { padding: 2.75rem calc(var(--edge) + var(--over)) 3rem 3.5rem; } .far h2 { font-size: 1.3rem; } .pick { display: flex; gap: 0.6rem; align-items: center; margin-bottom: 0.9rem; font-size: 1.5rem; font-weight: 600; line-height: 1.2; letter-spacing: -0.025em; } .far .mk-open { --mark: #b1b2fe; }
.who { display: flex; flex-wrap: wrap; gap: 0.75rem 2.5rem; margin-top: 1.5rem; padding-top: 0.9rem; border-top: 2px solid var(--ink); } .who dt { font-size: 0.875rem; } .who dd { font-weight: 600; overflow-wrap: anywhere; }
.levels li, .tested li { display: flex; gap: 0.75rem; align-items: flex-start; } .levels li + li { margin-top: 0.8rem; } .levels b { font-weight: 600; } .levels span { display: block; font-size: 0.9375rem; line-height: 1.4; } .levels p { display: flex; flex-wrap: wrap; gap: 0 0.5rem; align-items: center; } .levels em { padding: 0 0.6rem; border-radius: 99px; background: #fff; color: var(--after); font-size: 0.8125rem; font-style: normal; font-weight: 600; }
.places { grid-template-columns: calc(var(--edge) + var(--over) + var(--inner) / 3) calc(var(--inner) / 3) minmax(0, 1fr); margin-top: 1.4rem; } .places > * > div { padding: 1.75rem 2rem 2.25rem 2.5rem; } .places > :first-child > div { padding-left: calc(var(--edge) + var(--over)); } .places > :last-child > div { padding-right: calc(var(--edge) + var(--over)); }
.tall { --over: 0rem; transform: none; } .tall > * > div { transform: none; }
.p-ahead { background: var(--zone); } .p-waits { --wait: #ffe08a; background: var(--rule); color: #fff; } .p-stopped { --no: #ff8a73; background: var(--after); color: #fff; }
.places h3 { display: flex; gap: 0.6rem; align-items: center; margin-bottom: 0.9rem; font-size: 1.25rem; } .places li { padding-top: 0.55rem; border-top: 1px solid currentColor; } .places .quiet { color: inherit; }
.tight { padding-top: 1.25rem; } .unknown { max-width: 46em; }

.two { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 2rem 3rem; } .two > div { padding-top: 0.8rem; border-top: 2px solid var(--ink); }
.tested { margin-top: 0.8rem; } .tested span { display: block; color: var(--muted); font-size: 0.9375rem; line-height: 1.35; }
.two > div > ul:not(.tested) li { position: relative; padding-left: 1.1rem; } .two > div > ul:not(.tested) li::before { content: ""; position: absolute; top: 0.4em; left: 0.2rem; width: 3px; height: 0.8em; background: var(--rule); transform: skewX(-9deg); }
.next { max-width: 48em; margin-top: 1rem; counter-reset: n; } .next li { position: relative; padding-left: 2.4rem; counter-increment: n; } .next li + li { margin-top: 0.9rem; } .next li::before { content: counter(n); position: absolute; top: -0.05rem; left: 0; display: grid; place-items: center; width: 1.6rem; height: 1.6rem; border: 2px solid var(--rule); border-radius: 50%; font-size: 0.875rem; font-weight: 600; }

/* The options stand side by side, one column each, and the first column names the row. */
.wide { overflow-x: auto; margin-top: 1.25rem; } table { width: 100%; border-collapse: collapse; } th, td { padding: 0.65rem 1rem; border-bottom: 1px solid #cfd3de; text-align: left; vertical-align: top; } thead th, thead td { border-bottom: 2px solid var(--ink); font-size: 1.0625rem; } tbody th { width: 13rem; padding-left: 0; font-weight: 400; color: var(--muted); } td { font-weight: 600; } td small, thead small { display: block; margin-top: 0.15rem; color: var(--muted); font-size: 0.875rem; font-weight: 400; line-height: 1.4; } .is-best { background: var(--zone); } .is-best small { color: var(--ink); } .state { display: flex; gap: 0.5rem; align-items: center; } .bad { color: var(--no); }
.facts { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0 3rem; margin-top: 1rem; } .facts > div { padding: 0.55rem 0; border-top: 1px solid #cfd3de; } .facts dt { color: var(--muted); font-size: 0.875rem; } .facts dd { overflow-wrap: anywhere; }
footer { margin-top: 3rem; padding: 1.25rem var(--edge) 2rem; background: var(--tint); font-size: 0.9375rem; }

@media (max-width: 48rem) {
  .head, .places { --cut-line: min(15.84vw, 6rem); grid-template-columns: minmax(0, 1fr); margin-inline: 0; transform: none; } .head > * > div, .places > * > div, .places > :first-child > div, .places > :last-child > div { padding: 2rem 1.5rem calc(var(--cut-line) + 1rem); transform: none; } .far { border: 0; }
  .head > * + *, .places > * + * { margin-top: calc(var(--cut-line) * -1); clip-path: polygon(0 var(--cut-line), 100% 0, 100% 100%, 0 100%); } .head > :nth-child(n + 2) > div, .places > :nth-child(n + 2) > div { padding-top: calc(var(--cut-line) + 1.25rem); } .head > :last-child > div, .places > :last-child > div { padding-bottom: 2rem; }
  .two, .facts { grid-template-columns: minmax(0, 1fr); }
  table { width: auto; } thead th { min-width: 11rem; } tbody th, thead td { position: sticky; left: 0; width: 7rem; min-width: 7rem; padding-right: 0.5rem; background: #fff; }
}
@page { size: A4; margin: 10mm; }
@media print {
  html { font-size: 9pt; } h1 { font-size: 2.3rem; } .in { padding: 1.7rem 0 0; } .tight { padding-top: 0.9rem; }
  .head, .places { --edge: 1.5rem; } .head { grid-template-columns: calc(55% + 1rem) minmax(0, 1fr); } .places { grid-template-columns: calc((100% - var(--over) * 2) / 3 + var(--over)) calc((100% - var(--over) * 2) / 3) minmax(0, 1fr); }
  h2 { break-after: avoid; } section, .lean, tr, li { break-inside: avoid; } .wide { overflow: visible; } th, td { padding-block: 0.4rem; }
  footer { margin-top: 1.6rem; padding: 0.8rem 0 0; border-top: 1px solid #cfd3de; background: none; }
}
"#;
