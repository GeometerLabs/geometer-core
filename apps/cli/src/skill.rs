//! `geo skill`: offline embedded coding-assistant playbook and references.
//!
//! Embeds the exact version-matched `skills/geometer/SKILL.md` and reference
//! files at compile time so coding assistants and scripts can read Geometer's
//! workflow, exit codes, Charter authoring rules, fault catalog, and SDK
//! wrapping patterns in milliseconds with zero network or disk access.

use anyhow::{Result, bail};
use serde::Serialize;

const SKILL_MD: &str = include_str!("../../../skills/geometer/SKILL.md");
const REF_EXIT_CODES: &str = include_str!("../../../skills/geometer/references/exit-codes.md");
const REF_CHARTER_AUTHORING: &str = include_str!("../../../skills/geometer/references/charter-authoring.md");
const REF_FAULT_CATALOG: &str = include_str!("../../../skills/geometer/references/fault-catalog.md");
const REF_SDK_WRAPPING: &str = include_str!("../../../skills/geometer/references/sdk-wrapping.md");
const REF_DOUBLE_REFUND: &str = include_str!("../../../skills/geometer/examples/double-refund/README.md");

#[derive(Clone, Copy, Debug, Serialize)]
struct SkillRef {
    name: &'static str,
    path: &'static str,
    summary: &'static str,
    #[serde(skip_serializing)]
    content: &'static str,
}

const REFS: &[SkillRef] = &[
    SkillRef {
        name: "exit-codes",
        path: "references/exit-codes.md",
        summary: "Exact CLI exit-code table (including geo replay --adapter inversion).",
        content: REF_EXIT_CODES,
    },
    SkillRef {
        name: "charter-authoring",
        path: "references/charter-authoring.md",
        summary: "geometer.charter/1 schema, non-empty exclusions, fail-closed policies, and G1-G4 criteria.",
        content: REF_CHARTER_AUTHORING,
    },
    SkillRef {
        name: "fault-catalog",
        path: "references/fault-catalog.md",
        summary: "Consequential fault classes and all 13 ALLOWED_FAULTS identifiers.",
        content: REF_FAULT_CATALOG,
    },
    SkillRef {
        name: "sdk-wrapping",
        path: "references/sdk-wrapping.md",
        summary: "Wrapping MCP servers, Python, TypeScript, and Go agents with Guard and geo/2.",
        content: REF_SDK_WRAPPING,
    },
    SkillRef {
        name: "double-refund",
        path: "examples/double-refund/README.md",
        summary: "Minimal double-refund failure under timeout_after_effect vs ledger-reconciled fix.",
        content: REF_DOUBLE_REFUND,
    },
];

pub(crate) fn run_skill(reference: Option<&str>, list_refs: bool, json: bool) -> Result<i32> {
    let version = env!("CARGO_PKG_VERSION");

    if list_refs {
        if json {
            let out = serde_json::json!({
                "name": "geometer",
                "version": version,
                "references": REFS,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            println!("Geometer skill references (v{version}):");
            for r in REFS {
                println!("  {:<20} {}", r.name, r.summary);
            }
            println!("\nRun: geo skill --ref <name>");
        }
        return Ok(0);
    }

    if let Some(raw_name) = reference {
        let key = raw_name.trim().to_ascii_lowercase();
        let Some(found) = REFS.iter().find(|r| r.name == key) else {
            let valid: Vec<&str> = REFS.iter().map(|r| r.name).collect();
            bail!("unknown skill reference '{raw_name}' (available: {})", valid.join(", "));
        };
        if json {
            let out = serde_json::json!({
                "name": found.name,
                "version": version,
                "path": found.path,
                "summary": found.summary,
                "content": found.content,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            print!("{}", found.content);
        }
        return Ok(0);
    }

    if json {
        let out = serde_json::json!({
            "name": "geometer",
            "version": version,
            "path": "SKILL.md",
            "references": REFS,
            "content": SKILL_MD,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{SKILL_MD}");
    }
    Ok(0)
}
