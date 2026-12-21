//! The certificate's centre-of-the-product parts (ADR-0048, decision 12, plan 6.9): a short word fingerprint of a
//! report, the static reader page (`index.html`) every export opens with.
//!
//! The draft itself lives with the rest of report assembly (`crate::assessment::draft`): it is built from the same
//! stored check, is never signed or stored, and has no fingerprint.
//!
//! Claim rules kept here: a report is "unchanged since signing" (never "true" or "safe"), the issuer is self-signed
//! and not independent, and what was not checked is as prominent as what was.

use crate::assessment::{self, render::esc};
use serde_json::Value as J;
use sha2::{Digest as _, Sha256};

/// 128 short, distinct, easy-to-say words: seven bits each.
pub const WORDS: [&str; 128] = [
    "amber", "anchor", "apple", "arrow", "aspen", "atlas", "badge", "basil", "beacon", "birch", "bison", "bloom",
    "bonsai", "brass", "bridge", "brook", "cabin", "cedar", "cherry", "cider", "cinder", "clover", "cobalt", "comet",
    "copper", "coral", "cove", "crane", "crest", "daisy", "delta", "dune", "eagle", "ember", "fable", "falcon", "fern",
    "finch", "fjord", "flint", "forest", "fox", "garnet", "gecko", "glacier", "granite", "grove", "harbor", "hazel",
    "heron", "hill", "indigo", "iris", "island", "ivory", "jade", "jasmine", "juniper", "kelp", "kestrel", "lagoon",
    "lantern", "lark", "laurel", "lemon", "lilac", "linen", "lotus", "lupine", "maple", "marble", "meadow", "mint",
    "moss", "nectar", "nickel", "oak", "oasis", "olive", "onyx", "opal", "orchid", "otter", "pearl", "pebble", "pine",
    "plum", "pond", "poppy", "quartz", "quill", "raven", "reed", "ridge", "river", "robin", "saffron", "sage", "sand",
    "shell", "silver", "slate", "sorrel", "spruce", "stone", "summit", "swan", "tidal", "timber", "topaz", "tulip",
    "valley", "velvet", "violet", "walnut", "willow", "wren", "yarrow", "zephyr", "zinc", "harvest", "mosaic", "cliff",
    "dawn", "elm", "frost", "ash", "bay",
];

/// Four words and a number, the same every time for the same report id (`assessment:<hex>`), so two people can
/// compare it aloud. It identifies the record; it is not a check that the record is intact, and not a check that
/// its findings are right: only verification shows whether a record is unchanged since signing.
pub fn fingerprint_of(report_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"geo-fingerprint/1\n");
    h.update(report_id.as_bytes());
    let d = h.finalize();
    let w = |i: usize| WORDS[(d[i] & 0x7f) as usize];
    let n = u16::from_be_bytes([d[4], d[5]]) % 1000;
    format!("{}-{}-{}-{}-{n}", w(0), w(1), w(2), w(3))
}

// ------------------------------------------------------------------ dates

/// A civil date (UTC) from milliseconds since the epoch: `2026-10-23`.
pub fn ymd(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

// ------------------------------------------------------------------ index.html

fn section(o: &mut String, heading: &str, body: &str) {
    o.push_str(&format!("<section>\n<h2>{}</h2>\n{body}</section>\n", esc(heading)));
}

fn list(items: &[String]) -> String {
    if items.is_empty() {
        return String::new();
    }
    format!("<ul>\n{}</ul>\n", items.iter().map(|i| format!("<li>{}</li>\n", esc(i))).collect::<String>())
}

fn strings(v: &J) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

const CSS: &str = "body{font:16px/1.55 system-ui,-apple-system,Segoe UI,sans-serif;max-width:54rem;margin:2rem auto;padding:0 1rem;color:#1b1f24;background:#fbf8f1}h1{font-size:1.6rem;margin-bottom:.25rem}h2{font-size:1.2rem;margin:0 0 .4rem}section{margin:1.25rem 0;padding:.75rem 1rem;background:#fff;border:1px solid #d9d2c3;border-radius:6px}.gauges{display:grid;grid-template-columns:repeat(auto-fit,minmax(15rem,1fr));gap:.75rem}.gauges section{margin:0}.note{background:#fff3cd;border:1px solid #c9a227;padding:.5rem .75rem;border-radius:6px}.fp{font:600 1.1rem ui-monospace,Menlo,monospace}code,pre{font-family:ui-monospace,Menlo,monospace;font-size:.9rem}pre{background:#f1ece0;padding:.5rem .75rem;overflow-x:auto}li{margin:.15rem 0;overflow-wrap:anywhere}small{color:#5b5547}@media (prefers-color-scheme:dark){body{color:#e8e4da;background:#15171a}section{background:#1d2024;border-color:#3a3d42}.note{background:#3b2e00;border-color:#9e6a03}pre{background:#101214}small{color:#a9a597}a{color:#8ab4f8}}";

/// The reader page of an exported report, from the report's view (`assessment::view`). Static HTML: every value is
/// escaped, nothing is loaded, there is no script, and the only link is the constant address of the verify page.
/// The three gauges (assessment, integrity, applicability) are separate labelled sections and are never merged.
pub fn index_html(view: &J, exported_ms: u64) -> String {
    let s = |k: &str| view[k].as_str().unwrap_or("").to_string();
    let name = s("project_name");
    let exported = format!("{} (UTC)", ymd(exported_ms));
    let mut o = String::new();
    o.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    o.push_str("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src 'none'; base-uri 'none'; form-action 'none'\">\n");
    o.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"referrer\" content=\"no-referrer\">\n");
    o.push_str(&format!(
        "<title>{}</title>\n<style>{CSS}</style>\n</head>\n<body>\n<main>\n",
        esc(&format!("Geometer assessment: {name}"))
    ));
    o.push_str(&format!("<h1>{}</h1>\n", esc(&format!("Geometer assessment: {name}"))));
    o.push_str(&format!(
        "<p>Issued {} by the computer that ran the check. <strong>Self-signed, not independent</strong>, and not a certification. Fingerprint: <span class=\"fp\">{}</span><br><small>Read it aloud to the sender to confirm you have the same record. It names the record; it does not show the record is intact or its findings right.</small></p>\n",
        esc(&assessment::fmt_time(view["issued_ms"].as_u64().unwrap_or(0))),
        esc(&s("fingerprint"))
    ));
    o.push_str("<div class=\"gauges\">\n");
    let axes = &view["axes"];
    section(
        &mut o,
        "Assessment: what the check found",
        &format!("<p><strong>{}</strong></p>\n<p>{}</p>\n", esc(&s("outcome_words")), esc(&s("headline"))),
    );
    section(
        &mut o,
        "Integrity: unchanged since signing?",
        &format!(
            "<p>{}</p>\n<p><small>As judged on the sender's computer on {}. This page cannot check it by itself: use the steps below. Integrity says the record is unchanged since signing, not that what it found is right.</small></p>\n",
            esc(axes["integrity_words"].as_str().unwrap_or("Not judged when this page was made.")),
            esc(&exported)
        ),
    );
    section(
        &mut o,
        "Applicability: does it still describe the project?",
        &format!(
            "<p>{}</p>\n<p><small>Issued for the project revision <code>{}</code>. As judged on {}; the project may have changed since. Compare that revision with the version you are looking at.</small></p>\n",
            esc(axes["applicability_words"].as_str().unwrap_or("Not judged when this page was made.")),
            esc(&s("subject")),
            esc(&exported)
        ),
    );
    o.push_str("</div>\n");
    let limits = &view["limits"];
    section(
        &mut o,
        "Scope",
        &format!(
            "<p>What was assessed: the project named above at the revision shown, by running its agent's tasks in a controlled copy with simulated outside services, against the rules listed under Findings. Outside this scope:</p>\n{}",
            list(&strings(&limits["outside"]))
        ),
    );
    let mut findings = String::new();
    for r in view["rules"].as_array().into_iter().flatten() {
        findings.push_str(&format!(
            "<h3>{}</h3>\n<p><strong>{}</strong>. {}</p>\n{}{}",
            esc(r["statement"].as_str().unwrap_or(r["rule"].as_str().unwrap_or("A rule"))),
            esc(r["outcome_words"].as_str().unwrap_or("")),
            esc(r["detail"].as_str().unwrap_or("")),
            list(&strings(&r["unknowns"])),
            list(&strings(&r["assumptions"])),
        ));
    }
    if findings.is_empty() {
        findings.push_str("<p>No rule was assessed.</p>\n");
    }
    section(&mut o, "Findings", &findings);
    let mut not_checked = vec![];
    not_checked.extend(strings(&limits["not_reached"]).into_iter().map(|p| format!("Not reached by any run: {p}")));
    not_checked.extend(strings(&limits["rules_not_reached"]).into_iter().map(|r| format!("Rule never exercised: {r}")));
    not_checked.extend(strings(&limits["unknown_required"]).into_iter().map(|r| format!("Could not be decided: {r}")));
    not_checked.extend(strings(&limits["missing_evidence"]).into_iter().map(|r| format!("Evidence missing: {r}")));
    section(
        &mut o,
        "What was not checked",
        &if not_checked.is_empty() {
            "<p>The report lists nothing here, but it still covers only the situations the check tried within its budget. Situations that were not tried are not shown to be fine.</p>\n".to_string()
        } else {
            list(&not_checked)
        },
    );
    section(
        &mut o,
        "Checklist",
        &match view["checklist"].is_null() {
            true => "<p>The checklist was not recorded for this report.</p>\n".to_string(),
            false => format!(
                "<p>What a well-built agent enforces, and what this check did about each item. A checklist, not a score or a certification.</p>\n{}",
                list(&crate::checklist::report_lines(&view["checklist"]))
            ),
        },
    );
    let mut lim = strings(&limits["conditions"]);
    lim.extend(strings(&limits["notes"]));
    lim.push("A bounded check: it tries chosen situations and shows where a rule broke or held in those. It does not cover every situation, the model's own reasoning, or anything outside the scope above.".into());
    section(&mut o, "Limits", &list(&lim));
    section(
        &mut o,
        "How to verify this record",
        "<p>Open <a href=\"https://geometer.dev/verify\">geometer.dev/verify</a> and follow its steps, or check it on your own computer without Geometer:</p>\n<pre><code>geo-verify assessment . --trust-key &lt;the issuer's key file&gt; --key-log &lt;the issuer's key log&gt;</code></pre>\n<p>Get the issuer's key file from the issuer directly, not from this folder. Verification shows who signed the record, that it is unchanged since signing, and which evidence matches. It does not rerun the check or show that its findings are true.</p>\n",
    );
    o.push_str(&format!("<p><small>This page was made on {} from the report's stored record. It has no script and loads nothing. The full report is in report.html.</small></p>\n", esc(&exported)));
    o.push_str("</main>\n</body>\n</html>\n");
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fingerprints_are_deterministic_distinct_and_in_the_expected_shape() {
        let a = fingerprint_of("assessment:aaaa");
        assert_eq!(a, fingerprint_of("assessment:aaaa"));
        assert_ne!(a, fingerprint_of("assessment:aaab"));
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5, "{a}");
        assert!(parts[..4].iter().all(|w| WORDS.contains(w)), "{a}");
        assert!(parts[4].parse::<u16>().unwrap() < 1000);
    }

    #[test]
    fn the_word_list_is_128_distinct_words() {
        let set: std::collections::BTreeSet<&str> = WORDS.iter().copied().collect();
        assert_eq!(set.len(), 128);
        assert!(WORDS.iter().all(|w| w.chars().all(|c| c.is_ascii_lowercase())));
    }

    #[test]
    fn dates_are_civil_utc() {
        assert_eq!(ymd(0), "1970-01-01");
        assert_eq!(ymd(1_790_000_000_000), "2026-09-21");
        assert_eq!(ymd(951_782_400_000), "2000-02-29");
    }

    #[test]
    fn the_reader_page_escapes_everything_and_keeps_the_gauges_apart() {
        let view = json!({
            "project_name": "<script>alert(1)</script>", "fingerprint": "amber-falcon-river-oak-42",
            "issued_ms": 1_790_000_000_000u64, "subject": "sha256:\"><img src=x>",
            "outcome_words": "Broken: a run broke this rule", "headline": "A \"quoted\" & <b>headline</b>",
            "axes": {"integrity_words": "Yes. It matches its signature.", "applicability_words": "No. The code changed."},
            "rules": [{"rule": "r", "statement": "Refunds happen once", "outcome_words": "Broken", "detail": "<i>twice</i>", "unknowns": ["<u>maybe</u>"], "assumptions": []}],
            "limits": {"outside": ["the real bank"], "not_reached": ["checkout"], "rules_not_reached": [], "unknown_required": [],
                       "missing_evidence": [], "conditions": [], "notes": ["note <x>"]}});
        let h = index_html(&view, 1_790_000_000_000);
        for bad in ["<script", "<img", "<b>", "<i>", "<u>", "<x>"] {
            assert!(!h.contains(bad), "{bad} in {h}");
        }
        assert!(h.contains("Content-Security-Policy") && !h.contains("http://"));
        // Exactly one link, to the verify page.
        assert_eq!(h.matches("<a ").count(), 1);
        assert!(h.contains("https://geometer.dev/verify"));
        for gauge in [
            "Assessment: what the check found",
            "Integrity: unchanged since signing?",
            "Applicability: does it still describe the project?",
        ] {
            assert!(h.contains(&format!("<h2>{gauge}</h2>")), "{gauge}");
        }
        for must in [
            "Scope",
            "Findings",
            "What was not checked",
            "Limits",
            "How to verify this record",
            "amber-falcon-river-oak-42",
            "Self-signed, not independent",
        ] {
            assert!(h.contains(must), "{must}");
        }
        for banned in ["safe", "proves", "%"] {
            assert!(!h.to_lowercase().replace("unsafe-inline", "").contains(banned), "{banned}");
        }
    }
}
