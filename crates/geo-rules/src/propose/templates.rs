//! Templates applied to declared tool contracts. At most one committed
//! effect per logical intent is proposed only where a contract declares an
//! effectful operation with an intent key; an operation whose contract says
//! it has no business identity is recorded as not proposable, with the
//! contract's own reason. Argument allowlists and approval thresholds are
//! business intent a contract does not declare, so no template proposes them.

use super::*;

/// The provenance text Explore has reported for this template since R4.
pub const AT_MOST_ONCE_PROVENANCE: &str = "template: at most one effect per declared intent key";

/// Line of `name = "<operation>"` after `id = "<tool>"` in a tools file.
fn line_of(text: Option<&str>, tool: &Id, operation: &str) -> Option<u32> {
    let text = text?;
    let mut in_tool = false;
    for (n, l) in text.lines().enumerate() {
        let l = l.trim();
        if let Some(v) = l.strip_prefix("id") {
            in_tool = v.trim_start().strip_prefix('=').is_some_and(|v| v.trim().trim_matches('"') == tool.as_str());
        } else if in_tool
            && l.strip_prefix("name").is_some_and(|v| {
                v.trim_start().strip_prefix('=').is_some_and(|v| v.trim().trim_matches('"') == operation)
            })
        {
            return Some(n as u32 + 1);
        }
    }
    None
}

/// `path`/`text` locate the declarations (e.g. `.geometer/tools.toml`).
pub fn analyze(contracts: &[ToolContract], path: &str, text: Option<&str>) -> Found {
    let mut found = Found::default();
    for c in contracts {
        let name = format!("{}.{}", c.tool, c.operation);
        let src = |excerpt: String| {
            source(
                path,
                line_of(text, &c.tool, &c.operation),
                "tool-contract-template",
                RuleBasis::ContractTemplate,
                excerpt,
            )
        };
        match (&c.effect_class, &c.intent_key) {
            (EffectClass::Effect, IntentKey::Fields { names }) => found.proposals.push(Proposal {
                body: RuleBody::AtMostOnceEffect { tool: c.tool.clone(), operation: c.operation.clone() },
                unless: vec![],
                units: BTreeMap::new(),
                source: src(format!(
                    "{name}: effect with intent key ({}), semantics {}",
                    names.join(", "),
                    c.semantics
                )),
                id: Some(format!("candidate.{name}.at-most-once")),
                provenance: Some(AT_MOST_ONCE_PROVENANCE.into()),
            }),
            (EffectClass::Effect, IntentKey::Unsupported { reason }) => found.reject(
                src(format!("{name}: effect without an intent key")),
                RejectionClass::UnsupportedSemantics,
                &name,
                format!("at most once per intent is not proposable: {reason}"),
            ),
            (EffectClass::Unknown, _) => found.reject(
                src(format!("{name}: effect class not declared")),
                RejectionClass::UnsupportedSemantics,
                &name,
                "at most once per intent is not proposable: whether the operation has an effect is not declared",
            ),
            (EffectClass::Read, _) => {}
        }
    }
    found
}
