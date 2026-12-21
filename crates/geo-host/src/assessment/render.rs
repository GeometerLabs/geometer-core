//! The readable explanation of an assessment, in HTML and Markdown, from the
//! manifest alone (plan 10.2 item 3, ADR-0046).
//!
//! - **Same input, same bytes.** Nothing but the manifest goes in: no render
//!   time, no environment, maps in key order, times in fixed UTC.
//! - **Untrusted text stays text.** Every field from the manifest is escaped
//!   for HTML (and for Markdown, where raw HTML and link syntax pass through
//!   most renderers). No link is ever built from a manifest string: the only
//!   links point at evidence files inside the bundle, named from ids reduced
//!   to `[A-Za-z0-9._-]` and the digest. The page has no script and declares a
//!   policy that forbids loading anything.
//! - **Constraints first**, then findings, assumptions and limits, how to
//!   reproduce, what was assessed, the method and the evidence.
//! - The page never says the report is verified or still applies: that needs
//!   a verifier and the reader's keys and status. It says how to check.
//! - Optional model-written prose is not built (Deferred D39); the manifest is
//!   the record and this page is derived from it.

use geo_contracts::*;
use geo_verify::assessment::fmt_utc;

/// Where an evidence item's payload goes inside a bundle (also its link here).
pub fn evidence_path(e: &AssessmentEvidenceItem) -> String {
    let base: String =
        e.id.as_str()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
            .collect();
    let base = base.trim_start_matches('.').to_string();
    format!("evidence/{}-{}", if base.is_empty() { "item" } else { &base }, &e.digest.hex()[..8])
}

/// HTML text.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c if c.is_control() && c != '\n' && c != '\t' => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

/// Markdown text on one line: inline syntax, raw HTML and line breaks are neutralized.
pub fn md(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '!' | '|' | '<' | '>' | '&' | '~' => {
                o.push('\\');
                o.push(c);
            }
            '\n' | '\r' | '\t' => o.push(' '),
            c if c.is_control() => o.push(' '),
            c => o.push(c),
        }
    }
    o
}

pub fn outcome_words(o: AssessmentOutcome) -> &'static str {
    match o {
        AssessmentOutcome::ViolationFound => "Broken: a run broke this rule",
        AssessmentOutcome::NoViolationObservedWithinScope => {
            "Not seen broken within the stated limits (not proof that it cannot break)"
        }
        AssessmentOutcome::UnknownOrIncomplete => "Could not be decided: evidence was missing or incomplete",
        AssessmentOutcome::NotExercised => "Not checked: no run reached this rule's situation",
        AssessmentOutcome::ProvedForDeclaredModel => {
            "Proved for the declared formal model only, not for the running system"
        }
    }
}

fn overall_words(o: AssessmentOutcome) -> &'static str {
    match o {
        AssessmentOutcome::ViolationFound => "At least one rule was broken.",
        AssessmentOutcome::NoViolationObservedWithinScope => {
            "No rule was seen broken within the stated limits. This is not proof that none can be."
        }
        AssessmentOutcome::UnknownOrIncomplete => {
            "Incomplete: at least one required rule or piece of evidence is unknown, so nothing better is claimed."
        }
        AssessmentOutcome::NotExercised => "No rule was exercised.",
        AssessmentOutcome::ProvedForDeclaredModel => "Every required rule was proved for its declared model only.",
    }
}

fn binding_words(b: &RuleBinding) -> String {
    let mode = match b.mode {
        RuleMode::Explore => "Checked while exploring",
        RuleMode::Guard => "Enforced by Guard before a call",
        RuleMode::Prove => "Checked against recorded evidence",
    };
    match &b.support {
        BindingSupport::Supported => format!("{mode}: yes"),
        BindingSupport::Unsupported { reason } => format!("{mode}: no ({reason})"),
    }
}

fn artifact_banner(m: &AssessmentManifest) -> Option<String> {
    match m.artifact {
        AssessmentArtifactKind::Assessment => None,
        AssessmentArtifactKind::Example => {
            Some("This is an example of the report format. It is not an assessment of anything.".into())
        }
        AssessmentArtifactKind::RedactedDerivative => Some(format!(
            "This is a redacted copy made for sharing. It has its own id; the original is {}. Removed: see each evidence item.",
            m.derived_from.as_ref().map(|d| d.to_string()).unwrap_or_else(|| "not named".into())
        )),
    }
}

/// The structure both renderers walk.
struct Doc {
    blocks: Vec<Block>,
}

enum Block {
    H1(String),
    H2(String),
    H3(String),
    P(String),
    Note(String),
    /// Label, then items; each item is plain text.
    List(Option<String>, Vec<String>),
    /// Text, then a link target inside the bundle and its label.
    Link(String, String, String),
    Code(String),
}

fn build(a: &SystemAssessment) -> Doc {
    use Block::*;
    let m = &a.manifest;
    let mut d = vec![H1(format!("Assessment report: {}", m.subject.name))];
    if let Some(b) = artifact_banner(m) {
        d.push(Note(b));
    }
    d.push(H2("About this report".into()));
    d.push(List(
        None,
        vec![
            format!("Report id: {}", a.id),
            format!("Issued: {} by {}", fmt_utc(m.issued_ms), m.issuer.name),
            format!("Period checked: {} to {}", fmt_utc(m.assessed_from_ms), fmt_utc(m.assessed_to_ms)),
            format!("Made by: {}", m.issuer.generator),
            format!("Overall: {}", overall_words(m.summary.outcome)),
        ],
    ));
    d.push(P("This page is generated from the report's manifest; the manifest is the record. The page itself does not show whether the report is unchanged since it was signed or whether it still applies. To find out, check it as described at the end.".into()));

    // Constraints first.
    d.push(H2("The rules".into()));
    for r in &m.rules {
        d.push(H3(format!("{}{}", r.rule.id, if r.required { "" } else { " (optional)" })));
        d.push(P(r.statement.clone()));
        let mut items: Vec<String> = r.preconditions.clone();
        items.push(format!("Version {} (meaning digest {})", r.version, r.rule.digest));
        items.push(format!("Answered for by: {}", r.owner));
        items.extend(r.bindings.iter().map(binding_words));
        for x in &r.exceptions {
            items.push(format!("Authorized exception {}: {} ({}), by {}", x.id, x.scope, x.reason, x.authorized_by));
        }
        d.push(List(None, items));
    }

    d.push(H2("What the check found, rule by rule".into()));
    for f in &m.findings {
        d.push(H3(format!("{}: {}", f.rule, outcome_words(f.outcome))));
        d.push(P(f.statement.clone()));
        if !f.unknowns.is_empty() {
            d.push(List(Some("Unknown".into()), f.unknowns.clone()));
        }
        if !f.exclusions.is_empty() {
            d.push(List(Some("Excluded".into()), f.exclusions.clone()));
        }
        if !f.assumptions.is_empty() {
            d.push(List(Some("Assumed".into()), f.assumptions.clone()));
        }
        if !f.actions.is_empty() {
            d.push(List(
                Some("What was attempted, and what the provider confirmed".into()),
                f.actions
                    .iter()
                    .map(|x| {
                        format!(
                            "{} Sent: {}. Effect: {}.",
                            x.description,
                            x.dispatch.as_str().replace('_', " "),
                            x.effect.as_str().replace('_', " ")
                        )
                    })
                    .collect(),
            ));
        }
        let fid = match f.fidelity {
            Fidelity::Simulated => "test copies of the tools (simulated)",
            Fidelity::ProviderTestAccount => "the real provider in test mode",
            Fidelity::Live => "live tools",
        };
        d.push(List(
            None,
            vec![
                format!("Ran against: {fid}"),
                format!("Repeated from a clean start: {}", f.replay.as_str().replace('_', " ")),
            ],
        ));
        for e in f.evidence.iter().filter_map(|id| m.evidence.iter().find(|e| &e.id == id)) {
            d.push(Link("Evidence: ".into(), evidence_path(e), format!("{} ({})", e.id, e.note)));
        }
    }

    d.push(H2("Overall result".into()));
    d.push(P(overall_words(m.summary.outcome).into()));
    let ids = |v: &[Id]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    for (label, v) in [
        ("Broken", &m.summary.violation_found),
        ("Not seen broken within the limits", &m.summary.no_violation_observed),
        ("Could not be decided", &m.summary.unknown_or_incomplete),
        ("Not checked", &m.summary.not_exercised),
        ("Proved for a declared model", &m.summary.proved),
        ("Required rules left unresolved", &m.summary.incomplete_required),
        ("Required evidence missing", &m.summary.missing_evidence),
    ] {
        if !v.is_empty() {
            d.push(List(Some(label.into()), ids(v)));
        }
    }

    d.push(H2("Checklist".into()));
    match crate::checklist::from_notes(&m.notes) {
        Some(cl) => {
            d.push(P("What a well-built agent enforces, and what this check did about each item. It is a checklist, not a score or a certification: an item that was not checked is not shown to be fine.".into()));
            d.push(List(None, crate::checklist::report_lines(&cl)));
        }
        None => d.push(P("The checklist was not recorded for this report.".into())),
    }
    d.push(H2("Assumptions and limits".into()));
    d.push(P(m.claim.statement.clone()));
    d.push(List(Some("This applies only".into()), m.claim.conditions.clone()));
    for x in &m.methods {
        d.push(List(Some("Conditions of the check".into()), x.conditions.clone()));
        d.push(List(Some("Why it stopped".into()), x.termination.clone()));
        let mut nr = x.unexercised_paths.clone();
        nr.extend(x.unexercised_rules.iter().map(|r| format!("Rule {r} was never reached.")));
        if !nr.is_empty() {
            d.push(List(Some("Not reached".into()), nr));
        }
    }
    d.push(List(Some("Outside what was observed".into()), m.subject.boundary.outside.clone()));
    let other = crate::checklist::other_notes(&m.notes);
    if !other.is_empty() {
        d.push(List(Some("Notes".into()), other));
    }
    d.push(List(
        Some("Review".into()),
        vec![format!(
            "{}{}",
            match m.claim.review {
                AssessmentReview::Unreviewed => "Nobody reviewed this claim.",
                AssessmentReview::IssuerReviewed => "Reviewed by the issuer's own people (not independent).",
                AssessmentReview::IndependentReview => "Reviewed by a party outside the issuer.",
            },
            if m.claim.reviewers.is_empty() {
                String::new()
            } else {
                format!(" Reviewers: {}.", m.claim.reviewers.join(", "))
            }
        )],
    ));
    d.push(List(
        Some("It stops applying when".into()),
        m.claim.invalidation.iter().map(|t| t.as_str().replace('_', " ")).collect(),
    ));
    d.push(P(match m.claim.expires_ms {
        Some(t) => format!("The claim expires on {}.", fmt_utc(t)),
        None => "No expiry is declared. That is not a promise that it never goes stale.".into(),
    }));

    d.push(H2("How to reproduce".into()));
    let mut any = false;
    for f in m.findings.iter().filter(|f| f.outcome == AssessmentOutcome::ViolationFound) {
        any = true;
        d.push(H3(f.rule.to_string()));
        if let Some(w) = f.witnesses.iter().find(|w| w.as_str().starts_with("f-")) {
            d.push(P("Replay the problem from a clean start on this computer:".into()));
            d.push(Code(format!("geo replay {w}")));
            d.push(P("After changing the code, check whether the fix holds:".into()));
            d.push(Code(format!("geo verify {w} --path <your changed checkout>")));
        }
        for e in f.evidence.iter().filter_map(|id| m.evidence.iter().find(|e| &e.id == id)) {
            let what = match e.role {
                AssessmentEvidenceRole::Finding | AssessmentEvidenceRole::TrialRecord | AssessmentEvidenceRole::Log => {
                    "The original problem"
                }
                AssessmentEvidenceRole::LedgerEntry => "The recorded entry",
                AssessmentEvidenceRole::FixVerification => "A fix check",
                AssessmentEvidenceRole::PortableReplay | AssessmentEvidenceRole::ShrinkReport => "How to repeat it",
                _ => continue,
            };
            d.push(Link(format!("{what}: "), evidence_path(e), e.id.to_string()));
        }
    }
    if !any {
        d.push(P("No rule was broken, so there is nothing to replay. To repeat the check, run it again on the same revision.".into()));
    }

    d.push(H2("What was assessed".into()));
    let s = &m.subject;
    let mut items = vec![format!("Name: {}", s.name)];
    if let Some(r) = &s.revision {
        items.push(format!("Revision digest: {}", r.digest));
        if let Some(v) = &r.vcs {
            items.push(format!("Version control: {}", String::from_utf8_lossy(&v.encode())));
        }
        if !r.inputs.is_empty() {
            items.push(format!("Files the digest covers: {}", r.inputs.len()));
        }
    }
    if let Some(b) = &s.build {
        items.push(format!("Build digest: {b}"));
    }
    if let Some(e) = &s.environment {
        items.push(format!("Environment digest: {e}"));
    }
    for (k, v) in &s.config {
        items.push(format!("Configuration {k}: {v}"));
    }
    for (k, v) in &s.dependencies {
        items.push(format!("Dependency {k}: {v}"));
    }
    for x in &s.models {
        items.push(format!(
            "Model {}: {} ({}). {}",
            x.pin.binding,
            x.pin.model,
            x.precision.as_str().replace('_', " "),
            x.note
        ));
    }
    d.push(List(None, items));
    d.push(P(s.boundary.statement.clone()));
    d.push(List(Some("Observed".into()), s.boundary.covered.clone()));

    d.push(H2("How it was checked".into()));
    for x in &m.methods {
        let mut items = vec![
            format!("Method: {} ({})", x.kind.as_str().replace('_', " "), x.id),
            format!("Version: {}; rule evaluator: {}", x.version, x.verifier),
            x.sampling.clone(),
        ];
        if let Some(b) = &x.budget {
            items.push(format!("Budget per scenario: {} runs, {} decisions, depth {}", b.trials, b.permits, b.depth));
        }
        if let Some(r) = &x.reach {
            items.push(format!(
                "Reached: {} runs, {} decisions (counts, not a share of possible behaviour)",
                r.trials, r.permits
            ));
        }
        if !x.seeds.is_empty() {
            items.push(format!("Seeds: {}", x.seeds.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(", ")));
        }
        d.push(List(None, items));
    }

    d.push(H2("Evidence".into()));
    d.push(P("Each item is cited by the sha256 digest of its bytes. A file is in this folder only if the export included it; the bundle's index says which are included and why others are not.".into()));
    for e in &m.evidence {
        d.push(Link(
            format!(
                "{} ({}, {}, {}{}): {} ",
                e.id,
                e.role.as_str().replace('_', " "),
                if e.required { "required" } else { "optional" },
                e.privacy.as_str(),
                if e.payload == PayloadState::Present { String::new() } else { format!(", {}", e.payload.as_str()) },
                e.digest
            ),
            evidence_path(e),
            "open".into(),
        ));
    }

    d.push(H2("How to check this report".into()));
    d.push(P("Get the issuer's key file from the issuer directly (not from this folder: a key that travels with a report says nothing about who made it). Then run:".into()));
    d.push(Code("geo-verify assessment . --trust-key <the issuer's key file> --key-log <the issuer's key log>".into()));
    d.push(P("It checks that the report is unchanged, who signed it, which evidence is included and matches, and whether recent status says it still applies. It does not rerun the check or show that the findings are true.".into()));
    Doc { blocks: d }
}

const CSS: &str = "body{font:16px/1.5 system-ui,-apple-system,Segoe UI,sans-serif;max-width:52rem;margin:2rem auto;padding:0 1rem;color:#1b1f24;background:#fff}h1{font-size:1.6rem}h2{font-size:1.25rem;margin-top:2rem;border-bottom:1px solid #d0d7de}h3{font-size:1.05rem}.note{background:#fff8c5;border:1px solid #d4a72c;padding:.5rem .75rem}code,pre{font-family:ui-monospace,Menlo,monospace;font-size:.9rem}pre{background:#f6f8fa;padding:.5rem .75rem;overflow-x:auto}li{margin:.15rem 0;overflow-wrap:anywhere}@media (prefers-color-scheme:dark){body{color:#e6edf3;background:#0d1117}pre{background:#161b22}.note{background:#3b2e00;border-color:#9e6a03}h2{border-color:#30363d}a{color:#58a6ff}}";

/// The HTML page: self-contained, no script, nothing loaded.
pub fn html(a: &SystemAssessment) -> String {
    let doc = build(a);
    let mut o = String::new();
    o.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    o.push_str("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src 'none'; base-uri 'none'; form-action 'none'\">\n");
    o.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"referrer\" content=\"no-referrer\">\n");
    o.push_str(&format!(
        "<title>{}</title>\n<style>{CSS}</style>\n</head>\n<body>\n<main>\n",
        esc(&format!("Assessment report: {}", a.manifest.subject.name))
    ));
    for b in doc.blocks {
        match b {
            Block::H1(t) => o.push_str(&format!("<h1>{}</h1>\n", esc(&t))),
            Block::H2(t) => o.push_str(&format!("<h2>{}</h2>\n", esc(&t))),
            Block::H3(t) => o.push_str(&format!("<h3>{}</h3>\n", esc(&t))),
            Block::P(t) => o.push_str(&format!("<p>{}</p>\n", esc(&t))),
            Block::Note(t) => o.push_str(&format!("<p class=\"note\" role=\"note\">{}</p>\n", esc(&t))),
            Block::List(label, items) => {
                if items.is_empty() {
                    continue;
                }
                if let Some(l) = label {
                    o.push_str(&format!("<p><strong>{}</strong></p>\n", esc(&l)));
                }
                o.push_str("<ul>\n");
                for i in items {
                    o.push_str(&format!("<li>{}</li>\n", esc(&i)));
                }
                o.push_str("</ul>\n");
            }
            Block::Link(text, target, label) => {
                o.push_str(&format!("<p>{}<a href=\"{}\">{}</a></p>\n", esc(&text), esc(&target), esc(&label)))
            }
            Block::Code(t) => o.push_str(&format!("<pre><code>{}</code></pre>\n", esc(&t))),
        }
    }
    o.push_str("</main>\n</body>\n</html>\n");
    o
}

/// The Markdown version of the same page.
pub fn markdown(a: &SystemAssessment) -> String {
    let doc = build(a);
    let mut o = String::new();
    for b in doc.blocks {
        match b {
            Block::H1(t) => o.push_str(&format!("# {}\n\n", md(&t))),
            Block::H2(t) => o.push_str(&format!("## {}\n\n", md(&t))),
            Block::H3(t) => o.push_str(&format!("### {}\n\n", md(&t))),
            Block::P(t) => o.push_str(&format!("{}\n\n", md(&t))),
            Block::Note(t) => o.push_str(&format!("> **Note:** {}\n\n", md(&t))),
            Block::List(label, items) => {
                if items.is_empty() {
                    continue;
                }
                if let Some(l) = label {
                    o.push_str(&format!("**{}**\n\n", md(&l)));
                }
                for i in items {
                    o.push_str(&format!("- {}\n", md(&i)));
                }
                o.push('\n');
            }
            // The target is generated from [A-Za-z0-9._-/] only.
            Block::Link(text, target, label) => o.push_str(&format!("{}[{}]({target})\n\n", md(&text), md(&label))),
            Block::Code(t) => {
                o.push_str(&format!("```text\n{}\n```\n\n", t.replace("```", "'''").replace(['\n', '\r'], " ")))
            }
        }
    }
    o
}
