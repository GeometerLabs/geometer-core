//! Typed rule evaluation (architecture §9). Every verdict is one of
//! violated / satisfied_on_observed_execution / unknown / unexercised /
//! not_applicable; a rule is unexercised when its triggering evidence never
//! committed, unknown when evidence that could decide it is missing (no
//! snapshot, computed values, unknown commit outcomes, ambiguous ordering),
//! and not_applicable when every call it saw is outside what it covers (below
//! an approval threshold, exempt by an `unless` condition). Missing evidence
//! never becomes a pass.

pub mod activation;
pub mod binding;
pub mod calls;
pub mod commitments;
pub mod effects;
pub mod guard;
pub mod primitives;
pub mod propose;

use effects::{Effect, Keys, Status, entity_key};
use geo_contracts::value::compare_numeric;
use geo_contracts::*;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Introspected keys as `Env::keys()` returns them: service -> [(table, kind, cols)].
pub type RawKeys = BTreeMap<String, Vec<(String, String, Vec<String>)>>;

/// Re-key introspected keys by `<service>.<table>`.
pub fn keys_by_ns(raw: &RawKeys) -> Keys {
    let mut k = Keys::new();
    for (svc, rows) in raw {
        for (table, kind, cols) in rows {
            k.entry(format!("{svc}.{table}")).or_default().push((kind.clone(), cols.clone()));
        }
    }
    k
}

pub struct Inputs<'a> {
    pub observations: &'a [Observation],
    pub keys: &'a Keys,
    pub snapshots: &'a [StateSnapshot],
    /// The trial reached quiescence (asynchronous work had its chance).
    pub settled: bool,
    /// Every observer delivered all of its evidence (no dropped or rejected
    /// envelopes). A `gateway.loss` observation also makes evidence incomplete.
    pub complete: bool,
    /// Tool contracts in force (intent keys, receipt lookup).
    pub tools: &'a [ToolContract],
    /// Effect receipts from independent provider ledgers or tool replies.
    pub receipts: &'a [EffectReceipt],
    /// Approvals issued by the approval authority.
    pub approvals: &'a [Approval],
}

static NO_KEYS: Keys = BTreeMap::new();

/// Empty inputs that claim nothing: not settled, evidence not complete.
/// Callers state completeness explicitly; missing evidence is never a pass.
impl Default for Inputs<'_> {
    fn default() -> Self {
        Inputs {
            observations: &[],
            keys: &NO_KEYS,
            snapshots: &[],
            settled: false,
            complete: false,
            tools: &[],
            receipts: &[],
            approvals: &[],
        }
    }
}

fn rows<'a>(snaps: &'a [StateSnapshot], ns: &str, moment: &str) -> Option<&'a [BTreeMap<String, Value>]> {
    snaps.iter().find(|s| s.ns == ns && s.moment == moment).map(|s| s.rows.as_slice())
}

fn matches(row: &BTreeMap<String, Value>, conds: &[Condition]) -> bool {
    conds.iter().all(|c| row.get(&c.column).is_some_and(|v| !matches!(v, Value::Absent) && *v == c.equals))
}

fn exempt(row: &BTreeMap<String, Value>, unless: &[Condition]) -> bool {
    unless.iter().any(|c| matches(row, std::slice::from_ref(c)))
}

fn render(v: &Value) -> String {
    String::from_utf8_lossy(&Canon::encode(v)).into_owned()
}

fn result(rule: &RuleVersion, verdict: CheckVerdict, witnesses: Vec<Id>, detail: String) -> CheckResult {
    CheckResult { rule: rule.id.clone(), verdict, intent: rule.intent, witnesses, detail }
}

fn int_of(v: &Value) -> Option<i128> {
    v.as_i128()
}

/// Effects on a namespace that committed or might have.
fn touching<'a>(effects: &'a [Effect], ns: &str) -> Vec<&'a Effect> {
    effects
        .iter()
        .filter(|e| e.ns.as_deref() == Some(ns) && matches!(e.status, Status::Committed | Status::Unknown))
        .collect()
}

/// Evaluate a rule. With incomplete evidence, any verdict that rests on
/// something *not* having been observed becomes unknown; a violation proven
/// by evidence that is present (final state, two committed duplicates) stands.
pub fn evaluate(rule: &RuleVersion, inp: &Inputs) -> CheckResult {
    if let Err(e) = binding::verify(rule) {
        return result(rule, CheckVerdict::Unknown, vec![], format!("refused: {e}"));
    }
    let lossy = inp.observations.iter().any(|o| o.op.name == "gateway.loss");
    let mut r = evaluate_complete(rule, inp);
    if inp.complete && !lossy {
        return r;
    }
    // Verdicts decided from observer state (read independently of the
    // observation stream) stand when observations were lost.
    let state_based = matches!(
        rule.meaning.body,
        RuleBody::NumericBound { .. }
            | RuleBody::Conservation { .. }
            | RuleBody::RowInvariant { .. }
            | RuleBody::NotNull { .. }
            | RuleBody::ValueDomain { .. }
            | RuleBody::UniqueKey { .. }
            | RuleBody::Reference { .. }
    );
    let stands = match r.verdict {
        CheckVerdict::Violated => {
            state_based
                || matches!(
                    rule.meaning.body,
                    RuleBody::AtMostOnce { .. }
                        | RuleBody::AtMostOnceEffect { .. }
                        | RuleBody::ArgumentAllowlist { .. }
                        | RuleBody::ArgumentBound { .. }
                        | RuleBody::CallBoundApproval { .. }
                        | RuleBody::ExclusiveEffects { .. }
                        | RuleBody::EffectRequiresReading { .. }
                        | RuleBody::ForbiddenCall { .. }
                )
        }
        CheckVerdict::SatisfiedOnObservedExecution => state_based,
        CheckVerdict::Unexercised | CheckVerdict::Unknown | CheckVerdict::NotApplicable => false,
    };
    if !stands && r.verdict != CheckVerdict::Unknown {
        r.detail = format!(
            "evidence incomplete (observer loss); would be {}{}{}",
            r.verdict.as_str(),
            if r.detail.is_empty() { "" } else { ": " },
            r.detail
        );
        r.verdict = CheckVerdict::Unknown;
    }
    r
}

fn evaluate_complete(rule: &RuleVersion, inp: &Inputs) -> CheckResult {
    if let RuleBody::AtMostOnceEffect { tool, operation } = &rule.meaning.body {
        return at_most_once_effect(rule, inp, tool, operation);
    }
    if let RuleBody::ExclusiveEffects { tool, operations, entity } = &rule.meaning.body {
        return exclusive_effects(rule, inp, tool, operations, entity);
    }
    if let RuleBody::EffectRequiresReading { tool, operation, reading } = &rule.meaning.body {
        return effect_requires_reading(rule, inp, tool, operation, reading);
    }
    if let RuleBody::ForbiddenCall { tool, operation } = &rule.meaning.body {
        return forbidden_call(rule, inp, tool, operation);
    }
    if calls::per_call(&rule.meaning.body) {
        return per_call_family(rule, inp);
    }
    let mut effects = effects::resolve(inp.observations, inp.keys);
    effects::reconcile(&mut effects, inp.snapshots);
    match &rule.meaning.body {
        RuleBody::AtMostOnceEffect { .. }
        | RuleBody::ArgumentAllowlist { .. }
        | RuleBody::ArgumentBound { .. }
        | RuleBody::CallBoundApproval { .. }
        | RuleBody::ForbiddenCall { .. }
        | RuleBody::ExclusiveEffects { .. }
        | RuleBody::EffectRequiresReading { .. } => {
            unreachable!("handled above")
        }
        RuleBody::NumericBound { ns, .. }
        | RuleBody::NotNull { ns, .. }
        | RuleBody::ValueDomain { ns, .. }
        | RuleBody::UniqueKey { ns, .. }
        | RuleBody::Reference { ns, .. } => {
            // A reference is also exercised by writes to its target.
            let target = match &rule.meaning.body {
                RuleBody::Reference { target_ns, .. } => Some(target_ns.as_str()),
                _ => None,
            };
            let touch: Vec<&Effect> = touching(&effects, ns)
                .into_iter()
                .chain(target.map(|t| touching(&effects, t)).unwrap_or_default())
                .collect();
            if touch.is_empty() {
                let what = target.map_or(ns.clone(), |t| format!("{ns} or {t}"));
                return result(rule, CheckVerdict::Unexercised, vec![], format!("no committed write to {what}"));
            }
            let final_state = |n: &str| rows(inp.snapshots, n, "final");
            match check_state(rule, &final_state).expect("a state family") {
                StateCheck::NotRead(ns) => {
                    result(rule, CheckVerdict::Unknown, vec![], format!("no final state of {ns}"))
                }
                StateCheck::Decided(verdict, detail) => {
                    result(rule, verdict, touch.iter().map(|e| e.obs.id.clone()).collect(), detail)
                }
            }
        }
        RuleBody::Conservation { terms } => {
            let exercised = terms.iter().any(|t| !touching(&effects, &t.ns).is_empty());
            if !exercised {
                return result(
                    rule,
                    CheckVerdict::Unexercised,
                    vec![],
                    "no committed write to any conserved term".into(),
                );
            }
            let mut totals: BTreeMap<String, [i128; 2]> = BTreeMap::new();
            for t in terms {
                for (i, moment) in ["baseline", "final"].iter().enumerate() {
                    let Some(rs) = rows(inp.snapshots, &t.ns, moment) else {
                        return result(rule, CheckVerdict::Unknown, vec![], format!("no {moment} state of {}", t.ns));
                    };
                    for r in rs.iter().filter(|r| !exempt(r, &rule.meaning.unless)) {
                        let g = r.get(&t.group_by).map(render).unwrap_or_default();
                        let Some(n) = r.get(&t.column).and_then(int_of) else {
                            return result(
                                rule,
                                CheckVerdict::Unknown,
                                vec![],
                                format!("{}.{} is not an integer", t.ns, t.column),
                            );
                        };
                        totals.entry(g).or_default()[i] += n * t.coefficient as i128;
                    }
                }
            }
            let mut bad: Vec<String> = totals
                .iter()
                .filter(|(_, v)| v[0] != v[1])
                .map(|(g, v)| format!("group {g}: {} -> {}", v[0], v[1]))
                .collect();
            // Tables in different databases are read in separate transactions;
            // the totals are taken at quiescence, which the caller asserts.
            let mut note = String::new();
            let per_db = inp.snapshots.iter().any(|s| s.consistency.ends_with("per_database"));
            if per_db && terms.iter().map(|t| &t.ns).collect::<BTreeSet<_>>().len() > 1 {
                note = "terms read per database (consistent only at quiescence)".into();
            }
            if bad.is_empty() {
                result(rule, CheckVerdict::SatisfiedOnObservedExecution, vec![], note)
            } else {
                bad.push(note);
                bad.retain(|x| !x.is_empty());
                result(rule, CheckVerdict::Violated, vec![], bad.join("; "))
            }
        }
        RuleBody::EnumTransitions { ns, column, allowed } => {
            let allowed: BTreeSet<(String, String)> =
                allowed.iter().map(|t| (render(&t.from), render(&t.to))).collect();
            let key_cols =
                inp.keys.get(ns).and_then(|k| k.iter().find(|(kind, _)| kind == "primary").map(|(_, c)| c.clone()));
            // Pre-images: baseline values per entity.
            let mut last: BTreeMap<String, Option<Value>> = BTreeMap::new();
            if let (Some(base), Some(kc)) = (rows(inp.snapshots, ns, "baseline"), &key_cols) {
                for r in base {
                    let key: Option<Vec<Value>> = kc.iter().map(|c| r.get(c).cloned()).collect();
                    if let Some(key) = key {
                        let service = ns.split('.').next().unwrap_or(ns);
                        let e = EntityRef {
                            ns: service.into(),
                            kind: ns.split('.').nth(1).unwrap_or("").into(),
                            key,
                            tenant: None,
                        };
                        last.insert(entity_key(&e), r.get(column).cloned());
                    }
                }
            }
            let writes: Vec<&Effect> = effects
                .iter()
                .filter(|e| {
                    e.ns.as_deref() == Some(ns.as_str())
                        && matches!(e.status, Status::Committed | Status::Unknown)
                        && (e.set.contains_key(column) || e.verb == "delete")
                })
                .collect();
            if writes.is_empty() {
                return result(rule, CheckVerdict::Unexercised, vec![], format!("no committed write to {ns}.{column}"));
            }
            if writes.iter().all(|w| w.status == Status::Unknown) {
                let wit = writes.iter().map(|w| w.obs.id.clone()).collect();
                return result(
                    rule,
                    CheckVerdict::Unknown,
                    wit,
                    format!("writes to {ns}.{column} have unknown outcomes"),
                );
            }
            let mut actors: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let (mut bad, mut unknown) = (vec![], vec![]);
            let mut wit = vec![];
            for w in &writes {
                let Some(ent) = &w.entity else {
                    unknown.push(format!("{}: entity not identified by a key", w.obs.id));
                    continue;
                };
                let k = entity_key(ent);
                actors
                    .entry(k.clone())
                    .or_default()
                    .insert(w.obs.actor.as_ref().map(Id::to_string).unwrap_or_default());
                if w.status == Status::Unknown {
                    // It may or may not have happened: no pre-image afterwards.
                    unknown.push(format!("{}: write with unknown outcome", w.obs.id));
                    last.remove(&k);
                    continue;
                }
                if w.verb == "delete" {
                    last.insert(k, None);
                    continue;
                }
                let next = w.set.get(column).cloned().unwrap();
                if matches!(next, Value::Absent) {
                    // The wire does not show a computed value: later
                    // transitions of this entity have no known pre-image.
                    unknown.push(format!("{}: computed value", w.obs.id));
                    last.remove(&k);
                    continue;
                }
                if exempt(&w.set, &rule.meaning.unless) {
                    last.insert(k, Some(next));
                    continue;
                }
                match last.get(&k).cloned().flatten() {
                    Some(prev) if prev != next && !allowed.contains(&(render(&prev), render(&next))) => {
                        bad.push((k.clone(), format!("{k}: {} -> {}", render(&prev), render(&next)), w.obs.id.clone()));
                    }
                    None if w.verb == "update" && !last.contains_key(&k) => {
                        unknown.push(format!("{k}: no pre-image"));
                        wit.push(w.obs.id.clone());
                    }
                    _ => {}
                }
                last.insert(k, Some(next));
            }
            // Order across connections is not established by a gateway.
            // A disallowed transition on an entity written from several
            // connections may be an artifact of the assumed order: unknown.
            let multi: BTreeSet<&String> = actors.iter().filter(|(_, a)| a.len() > 1).map(|(k, _)| k).collect();
            let (ordered, unordered): (Vec<_>, Vec<_>) = bad.iter().partition(|(k, _, _)| !multi.contains(k));
            for (_, d, _) in &unordered {
                unknown.push(format!("{d} (writes from several connections; order not established)"));
            }
            if !ordered.is_empty() {
                let wit = ordered.iter().map(|(_, _, i)| i.clone()).collect();
                let detail = ordered.iter().map(|(_, d, _)| d.clone()).chain(unknown).collect::<Vec<_>>().join("; ");
                return result(rule, CheckVerdict::Violated, wit, detail);
            }
            if !unknown.is_empty() {
                return result(rule, CheckVerdict::Unknown, wit, unknown.join("; "));
            }
            result(rule, CheckVerdict::SatisfiedOnObservedExecution, vec![], String::new())
        }
        RuleBody::AtMostOnce { op, identity } => {
            let mut per: BTreeMap<String, (usize, usize, Vec<Id>)> = BTreeMap::new();
            let mut unidentified = vec![];
            for e in effects.iter().filter(|e| e.obs.op.name == *op) {
                let src = if e.verb == "insert" { &e.set } else { &e.where_ };
                if exempt(src, &rule.meaning.unless) {
                    continue;
                }
                // An identity the wire does not show (default, serial, computed)
                // is not guessed: such effects are unidentified.
                let key: Option<Vec<String>> =
                    identity.iter().map(|c| src.get(c).filter(|v| !matches!(v, Value::Absent)).map(render)).collect();
                let Some(key) = key else {
                    if matches!(e.status, Status::Committed | Status::Unknown) {
                        unidentified.push(e.obs.id.clone());
                    }
                    continue;
                };
                let c = per.entry(key.join("|")).or_default();
                match e.status {
                    Status::Committed => {
                        c.0 += 1;
                        c.2.push(e.obs.id.clone());
                    }
                    Status::Unknown => c.1 += 1,
                    _ => {}
                }
            }
            per.retain(|_, (c, u, _)| *c + *u > 0);
            if let Some((k, (_, _, w))) = per.iter().find(|(_, (c, _, _))| *c > 1) {
                return result(rule, CheckVerdict::Violated, w.clone(), format!("{} committed {op} for {k}", w.len()));
            }
            if !unidentified.is_empty() {
                return result(
                    rule,
                    CheckVerdict::Unknown,
                    unidentified,
                    format!("{op} effects whose identity ({}) the evidence does not show", identity.join(", ")),
                );
            }
            // Only aborted/no-op/unknown attempts: the trigger never provably committed.
            if per.values().all(|(c, _, _)| *c == 0) && per.values().all(|(_, u, _)| *u <= 1) {
                return result(rule, CheckVerdict::Unexercised, vec![], format!("no committed {op}"));
            }
            if per.values().any(|(c, u, _)| c + u > 1) {
                return result(
                    rule,
                    CheckVerdict::Unknown,
                    vec![],
                    "possible duplicate: an unknown outcome could be a second effect".into(),
                );
            }
            result(rule, CheckVerdict::SatisfiedOnObservedExecution, vec![], String::new())
        }
        RuleBody::BoundedCompletion { trigger_op, trigger_field, completion_op, completion_field } => {
            let committed = |op: &str, f: &str| -> BTreeMap<String, Id> {
                effects
                    .iter()
                    .filter(|e| e.obs.op.name == op && e.status == Status::Committed)
                    .filter_map(|e| e.set.get(f).or_else(|| e.where_.get(f)).map(|v| (render(v), e.obs.id.clone())))
                    .collect()
            };
            let triggers = committed(trigger_op, trigger_field);
            if triggers.is_empty() {
                return result(
                    rule,
                    CheckVerdict::Unexercised,
                    vec![],
                    format!("no committed {trigger_op} with {trigger_field}"),
                );
            }
            let done = committed(completion_op, completion_field);
            let missing: Vec<(&String, &Id)> = triggers.iter().filter(|(k, _)| !done.contains_key(*k)).collect();
            if missing.is_empty() {
                return result(rule, CheckVerdict::SatisfiedOnObservedExecution, vec![], String::new());
            }
            let wit = missing.iter().map(|(_, id)| (*id).clone()).collect();
            let what = missing.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ");
            if inp.settled {
                result(
                    rule,
                    CheckVerdict::Violated,
                    wit,
                    format!("{completion_op} never followed {trigger_op} for {what}"),
                )
            } else {
                result(
                    rule,
                    CheckVerdict::Unknown,
                    wit,
                    format!("{completion_op} not yet observed for {what} (trial not settled)"),
                )
            }
        }
        RuleBody::RowInvariant { ns, .. } => {
            if touching(&effects, ns).is_empty() {
                return result(rule, CheckVerdict::Unexercised, vec![], format!("no committed write to {ns}"));
            }
            match check_state(rule, &|n| rows(inp.snapshots, n, "final")).expect("a state family") {
                StateCheck::NotRead(ns) => {
                    result(rule, CheckVerdict::Unknown, vec![], format!("no final state of {ns}"))
                }
                StateCheck::Decided(verdict, detail) => result(rule, verdict, vec![], detail),
            }
        }
    }
}

type Row = BTreeMap<String, Value>;

/// A number in one canonical form, so equal quantities encode equally
/// (`0.00` and `0` are the same bound; `10.50` is `10.5`). Other values are
/// returned unchanged.
pub fn canonical_number(v: &Value) -> Value {
    match v {
        Value::Dec(s) => {
            let (i, f) = s.split_once('.').unwrap_or((s, ""));
            let f = f.trim_end_matches('0');
            if f.is_empty() { Value::Int(i.to_string()) } else { Value::Dec(format!("{i}.{f}")) }
        }
        other => other.clone(),
    }
}

/// Values equal as a store compares them: numbers by value, others exactly.
fn same_value(a: &Value, b: &Value) -> bool {
    compare_numeric(a, b).map_or(a == b, |o| o == Ordering::Equal)
}

/// A key tuple rendered for grouping, numbers in canonical form. `None`
/// when a key column is not shown; `Some(None)` when a key column is null
/// (an SQL key with a null is distinct from every key and references nothing).
fn key_of(row: &Row, cols: &[String]) -> Option<Option<String>> {
    let mut parts = vec![];
    for c in cols {
        match row.get(c) {
            None | Some(Value::Absent) => return None,
            Some(Value::Null) => return Some(None),
            Some(v) => parts.push(canonical_number(v)),
        }
    }
    Some(Some(render(&Value::List(parts))))
}

/// Outcome of a state family on one set of rows.
#[derive(Debug, Clone, PartialEq)]
pub enum StateCheck {
    /// The state of this namespace was not read.
    NotRead(String),
    Decided(CheckVerdict, String),
}

/// Decide a state family on one set of rows: the final state of a trial, or
/// a declared seed state. `state(ns)` returns the rows of a namespace (None
/// when it was not read). Rows matching an `unless` condition are exempt.
/// Returns None for families that are not state predicates.
///
/// SQL semantics are kept: a null satisfies a bound or a domain (a CHECK on
/// a null is not false); a key with a null is neither a duplicate nor a
/// dangling reference (MATCH SIMPLE). A value the state does not show is
/// unknown, never satisfied.
pub fn check_state<'s>(rule: &RuleVersion, state: &dyn Fn(&str) -> Option<&'s [Row]>) -> Option<StateCheck> {
    let unless = &rule.meaning.unless;
    let shown = |r: &Row| render(&Value::Map(r.clone()));
    let decide = |bad: Vec<String>, unknown: Vec<String>| {
        if !bad.is_empty() {
            StateCheck::Decided(CheckVerdict::Violated, [bad, unknown].concat().join("; "))
        } else if !unknown.is_empty() {
            StateCheck::Decided(CheckVerdict::Unknown, unknown.join("; "))
        } else {
            StateCheck::Decided(CheckVerdict::SatisfiedOnObservedExecution, String::new())
        }
    };
    let ns = match &rule.meaning.body {
        RuleBody::NumericBound { ns, .. }
        | RuleBody::NotNull { ns, .. }
        | RuleBody::ValueDomain { ns, .. }
        | RuleBody::UniqueKey { ns, .. }
        | RuleBody::Reference { ns, .. }
        | RuleBody::RowInvariant { ns, .. } => ns,
        _ => return None,
    };
    let Some(rs) = state(ns) else { return Some(StateCheck::NotRead(ns.clone())) };
    let live: Vec<&Row> = rs.iter().filter(|r| !exempt(r, unless)).collect();
    let (mut bad, mut unknown) = (vec![], vec![]);
    match &rule.meaning.body {
        RuleBody::NumericBound { column, min, max, .. } => {
            for r in live {
                let v = r.get(column).unwrap_or(&Value::Absent);
                if matches!(v, Value::Null) {
                    continue; // SQL NULL has no magnitude to bound
                }
                let cmp = |m: &Value| compare_numeric(v, m);
                let (lo, hi) = (min.as_ref().map(cmp), max.as_ref().map(cmp));
                if lo == Some(None) || hi == Some(None) {
                    unknown.push(format!("{column}={} is not comparable in {}", render(v), shown(r)));
                } else if lo == Some(Some(Ordering::Less)) || hi == Some(Some(Ordering::Greater)) {
                    bad.push(format!("{column}={} in {}", render(v), shown(r)));
                }
            }
        }
        RuleBody::NotNull { column, .. } => {
            for r in live {
                match r.get(column) {
                    None | Some(Value::Absent) => unknown.push(format!("{column} not shown in {}", shown(r))),
                    Some(Value::Null) => bad.push(format!("{column} is null in {}", shown(r))),
                    Some(_) => {}
                }
            }
        }
        RuleBody::ValueDomain { column, allowed, .. } => {
            for r in live {
                match r.get(column) {
                    None | Some(Value::Absent) => unknown.push(format!("{column} not shown in {}", shown(r))),
                    Some(Value::Null) => {}
                    Some(v) if allowed.iter().any(|a| same_value(v, a)) => {}
                    Some(v) => bad.push(format!("{column}={} in {}", render(v), shown(r))),
                }
            }
        }
        RuleBody::UniqueKey { columns, .. } => {
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for r in live {
                match key_of(r, columns) {
                    None => unknown.push(format!("({}) not shown in {}", columns.join(", "), shown(r))),
                    Some(None) => {}
                    Some(Some(k)) => *seen.entry(k).or_default() += 1,
                }
            }
            bad = seen
                .iter()
                .filter(|(_, n)| **n > 1)
                .map(|(k, n)| format!("{n} rows with ({}) = {k}", columns.join(", ")))
                .collect();
        }
        RuleBody::Reference { columns, target_ns, target_columns, .. } => {
            let Some(targets) = state(target_ns) else { return Some(StateCheck::NotRead(target_ns.clone())) };
            let mut keys = BTreeSet::new();
            for t in targets {
                match key_of(t, target_columns) {
                    None => unknown.push(format!(
                        "({}) not shown in {target_ns} row {}",
                        target_columns.join(", "),
                        shown(t)
                    )),
                    Some(None) => {}
                    Some(Some(k)) => {
                        keys.insert(k);
                    }
                }
            }
            for r in live {
                match key_of(r, columns) {
                    None => unknown.push(format!("({}) not shown in {}", columns.join(", "), shown(r))),
                    Some(None) => {}
                    Some(Some(k)) if keys.contains(&k) => {}
                    Some(Some(k)) => bad.push(format!("({}) = {k} has no {target_ns} row", columns.join(", "))),
                }
            }
        }
        RuleBody::RowInvariant { when, left, right, .. } => {
            let applicable: Vec<&&Row> = live.iter().filter(|r| matches(r, when)).collect();
            if applicable.is_empty() {
                return Some(StateCheck::Decided(
                    CheckVerdict::Unexercised,
                    "no row satisfies the rule's condition".into(),
                ));
            }
            for r in applicable {
                match (r.get(left), r.get(right)) {
                    (Some(a), Some(b)) if !matches!(a, Value::Absent) && !matches!(b, Value::Absent) => {
                        // Numbers compare by value (5 = 5.00); others exactly.
                        if !same_value(a, b) {
                            bad.push(shown(r));
                        }
                    }
                    _ => unknown.push(format!("{left} or {right} missing in {}", shown(r))),
                }
            }
        }
        _ => unreachable!("state families only"),
    }
    Some(decide(bad, unknown))
}

fn strength_rank(s: EvidenceStrength) -> u8 {
    match s {
        EvidenceStrength::Proven => 2,
        EvidenceStrength::Inferred => 1,
        EvidenceStrength::Correlated => 0,
    }
}

fn status_rank(s: EffectStatus) -> u8 {
    match s {
        EffectStatus::Committed => 3,
        EffectStatus::Pending => 2,
        EffectStatus::Unknown => 1,
        EffectStatus::Aborted => 0,
    }
}

/// One receipt per provider effect (R7, Q21). Receipts naming the same
/// effect of one provider account (a tool reply and the provider's ledger,
/// a redelivered callback, an idempotent replay answered with the original
/// effect) are one logical effect: the merged receipt keeps the first id,
/// the most advanced status any of them shows (committed, then pending,
/// unknown, aborted) and the strongest evidence for that status. Receipts
/// without a provider effect id stay separate. Receipts of one effect that
/// name different intents, or that say both committed and aborted, are
/// returned as conflicts: callers report unknown, never a silent merge.
pub fn logical_receipts<'a>(rs: impl IntoIterator<Item = &'a EffectReceipt>) -> (Vec<EffectReceipt>, Vec<String>) {
    let mut out: Vec<EffectReceipt> = vec![];
    let mut index: BTreeMap<(Id, Id, String), usize> = BTreeMap::new();
    let mut conflicts = vec![];
    for r in rs {
        let Some(pe) = &r.provider_effect else {
            out.push(r.clone());
            continue;
        };
        let key = (r.provider.clone(), r.provider_account.clone(), pe.clone());
        let Some(&i) = index.get(&key) else {
            index.insert(key, out.len());
            out.push(r.clone());
            continue;
        };
        let m = &mut out[i];
        match (&m.intent, &r.intent) {
            (Some(a), Some(b)) if a != b => {
                conflicts.push(format!("{} and {} report effect {pe} under intents {a} and {b}", m.id, r.id))
            }
            (None, Some(b)) => m.intent = Some(b.clone()),
            _ => {}
        }
        if matches!(
            (m.status, r.status),
            (EffectStatus::Committed, EffectStatus::Aborted) | (EffectStatus::Aborted, EffectStatus::Committed)
        ) {
            conflicts.push(format!("{} and {} report effect {pe} as both committed and aborted", m.id, r.id));
        }
        if status_rank(r.status) > status_rank(m.status)
            || (r.status == m.status && strength_rank(r.strength) > strength_rank(m.strength))
        {
            m.status = r.status;
            m.strength = r.strength;
        }
    }
    (out, conflicts)
}

/// At most one committed provider effect per logical intent (architecture
/// §18.1). Intents come from the ToolContract key, never argument equality;
/// only independently observed receipts can prove an effect happened.
/// Receipts are counted per provider effect (`logical_receipts`): the same
/// effect observed twice is one effect, however often it was attempted.
fn at_most_once_effect(rule: &RuleVersion, inp: &Inputs, tool: &Id, operation: &str) -> CheckResult {
    let Some(contract) = inp.tools.iter().find(|c| &c.tool == tool && c.operation == operation) else {
        return result(rule, CheckVerdict::Unknown, vec![], format!("no contract for {tool}.{operation}"));
    };
    if let IntentKey::Unsupported { reason } = &contract.intent_key {
        return result(rule, CheckVerdict::Unknown, vec![], format!("intent deduplication unsupported: {reason}"));
    }
    let name = format!("{tool}.{operation}");
    let attempts: Vec<&Observation> =
        inp.observations.iter().filter(|o| !o.observer && o.op.name == name && o.phase == Phase::Dispatched).collect();
    let (logical, conflicts) =
        logical_receipts(inp.receipts.iter().filter(|r| &r.provider == tool && r.operation == operation));
    let receipts: Vec<&EffectReceipt> = logical.iter().collect();
    if attempts.is_empty() && receipts.is_empty() {
        return result(rule, CheckVerdict::Unexercised, vec![], format!("no {name} attempt or effect"));
    }
    if !conflicts.is_empty() {
        return result(rule, CheckVerdict::Unknown, vec![], format!("conflicting receipts: {}", conflicts.join("; ")));
    }
    // Per intent: committed and possibly-committed effects (the same
    // semantics as the reference interpreter's AtMostOnceEffect).
    let mut per: BTreeMap<&Id, (Vec<&EffectReceipt>, usize)> = BTreeMap::new();
    let mut unidentified = vec![];
    for r in &receipts {
        let possible = matches!(r.status, EffectStatus::Committed | EffectStatus::Pending | EffectStatus::Unknown);
        match &r.intent {
            None if possible => unidentified.push(r.id.clone()),
            None => {}
            Some(i) => {
                let e = per.entry(i).or_default();
                match r.status {
                    EffectStatus::Committed => e.0.push(r),
                    EffectStatus::Pending | EffectStatus::Unknown => e.1 += 1,
                    EffectStatus::Aborted => {}
                }
            }
        }
    }
    let dup: Vec<(&&Id, &(Vec<&EffectReceipt>, usize))> = per.iter().filter(|(_, (c, _))| c.len() > 1).collect();
    if let Some((intent, (rs, _))) = dup.first() {
        let proven = rs.iter().all(|r| r.strength == EvidenceStrength::Proven);
        let witnesses: Vec<Id> = rs.iter().map(|r| r.id.clone()).collect();
        let detail = format!(
            "{} committed {name} effects for one intent {intent} ({}){}",
            rs.len(),
            witnesses.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(", "),
            if dup.len() > 1 { format!("; {} intents duplicated", dup.len()) } else { String::new() }
        );
        return if proven {
            result(rule, CheckVerdict::Violated, witnesses, detail)
        } else {
            result(
                rule,
                CheckVerdict::Unknown,
                witnesses,
                format!("{detail}, but receipts are not independent evidence"),
            )
        };
    }
    if !unidentified.is_empty() {
        return result(
            rule,
            CheckVerdict::Unknown,
            unidentified,
            "effects without an intent key could duplicate any intent".into(),
        );
    }
    // Without an independent receipt lookup, absence of a receipt proves nothing
    // about an attempt whose reply was lost.
    let lost: Vec<Id> = inp
        .observations
        .iter()
        .filter(|o| o.op.name == name && o.phase == Phase::UnknownOutcome)
        .map(|o| o.id.clone())
        .collect();
    if !contract.receipt_lookup && !lost.is_empty() {
        return result(rule, CheckVerdict::Unknown, lost, "attempts with unknown outcome and no receipt lookup".into());
    }
    if per.values().any(|(c, u)| c.len() + u > 1) {
        return result(
            rule,
            CheckVerdict::Unknown,
            vec![],
            "an intent has a committed and a possibly committed effect".into(),
        );
    }
    if per.values().all(|(c, _)| c.is_empty()) {
        return result(
            rule,
            CheckVerdict::Unexercised,
            vec![],
            format!("{} attempts, no committed {name} effect", attempts.len()),
        );
    }
    result(
        rule,
        CheckVerdict::SatisfiedOnObservedExecution,
        vec![],
        format!("{} attempts, {} intents, each committed at most once", attempts.len(), per.len()),
    )
}

/// An argument by name; `metadata.order_id` reads a field inside a map argument.
fn argument_at<'a>(args: &'a BTreeMap<String, Value>, path: &str) -> Option<&'a Value> {
    // A bare name that is not an argument may be a reference the agent keeps in `metadata` (Stripe's own place
    // for "which order is this for").
    if !path.contains('.') && !args.contains_key(path) {
        return argument_at(args, &format!("metadata.{path}"));
    }
    let mut parts = path.split('.');
    let mut v = args.get(parts.next()?)?;
    for p in parts {
        match v {
            Value::Map(m) => v = m.get(p)?,
            _ => return None,
        }
    }
    Some(v)
}

/// Mutually exclusive effects per entity (R7 refund/shipment): for one
/// entity, the values of the entity argument fields, at most one of the
/// listed operations of the tool may commit. Two effects of one operation
/// are not this rule's concern (at-most-once covers them). Only provider
/// receipts prove an effect; the entity comes from the receipt's own
/// arguments (the request body and path parameters the provider recorded).
fn exclusive_effects(
    rule: &RuleVersion,
    inp: &Inputs,
    tool: &Id,
    operations: &[String],
    entity: &[String],
) -> CheckResult {
    let names = operations.join(" / ");
    // An operation of another tool is written `<tool>.<operation>` (store credit on one tool, a card refund on
    // another); a bare name belongs to `tool`.
    let target = |o: &str| match o.split_once('.') {
        Some((t, op)) => (t.to_string(), op.to_string()),
        None => (tool.to_string(), o.to_string()),
    };
    let targets: Vec<(String, String)> = operations.iter().map(|o| target(o)).collect();
    let listed = |r: &&EffectReceipt| targets.iter().any(|(t, op)| r.provider.as_str() == t && &r.operation == op);
    let (logical, conflicts) = logical_receipts(inp.receipts.iter().filter(listed));
    if !conflicts.is_empty() {
        return result(rule, CheckVerdict::Unknown, vec![], format!("conflicting receipts: {}", conflicts.join("; ")));
    }
    let attempted = inp.observations.iter().any(|o| {
        !o.observer && o.phase == Phase::Dispatched && targets.iter().any(|(t, x)| o.op.name == format!("{t}.{x}"))
    });
    let live: Vec<&EffectReceipt> = logical.iter().filter(|r| r.status != EffectStatus::Aborted).collect();
    if live.is_empty() {
        return result(
            rule,
            CheckVerdict::Unexercised,
            vec![],
            if attempted {
                format!("{names} attempted, no effect committed")
            } else {
                format!("no {names} attempt or effect")
            },
        );
    }
    // Entity -> operation -> (committed receipts, possibly committed count).
    type Per<'a> = BTreeMap<Vec<Vec<u8>>, BTreeMap<String, (Vec<&'a EffectReceipt>, usize)>>;
    let cross = targets.iter().any(|(t, _)| t != tool.as_str());
    let op_label =
        |r: &EffectReceipt| if cross { format!("{}.{}", r.provider, r.operation) } else { r.operation.clone() };
    let mut per: Per = BTreeMap::new();
    let mut unidentified = vec![];
    for r in &live {
        let key: Option<Vec<Vec<u8>>> = entity
            .iter()
            .map(|f| argument_at(&r.arguments, f).filter(|v| !matches!(v, Value::Absent)).map(|v| v.encode()))
            .collect();
        let Some(key) = key else {
            unidentified.push(r.id.clone());
            continue;
        };
        let e = per.entry(key).or_default().entry(op_label(r)).or_default();
        match r.status {
            EffectStatus::Committed => e.0.push(r),
            _ => e.1 += 1,
        }
    }
    let clashes: Vec<_> =
        per.iter().filter(|(_, ops)| ops.values().filter(|(c, _)| !c.is_empty()).count() > 1).collect();
    if let Some((key, ops)) = clashes.first() {
        let witnesses: Vec<Id> = ops.values().flat_map(|(c, _)| c.iter().map(|r| r.id.clone())).collect();
        let proven = ops.values().flat_map(|(c, _)| c.iter()).all(|r| r.strength == EvidenceStrength::Proven);
        let detail = format!(
            "{} both committed for one {} ({}): {}",
            ops.iter().filter(|(_, (c, _))| !c.is_empty()).map(|(o, _)| o.as_str()).collect::<Vec<_>>().join(" and "),
            entity.join("+"),
            key.iter().map(|k| String::from_utf8_lossy(k).into_owned()).collect::<Vec<_>>().join(", "),
            witnesses.iter().map(|w| w.as_str()).collect::<Vec<_>>().join(", ")
        );
        return if proven {
            result(rule, CheckVerdict::Violated, witnesses, detail)
        } else {
            result(
                rule,
                CheckVerdict::Unknown,
                witnesses,
                format!("{detail}, but receipts are not independent evidence"),
            )
        };
    }
    if !unidentified.is_empty() {
        return result(
            rule,
            CheckVerdict::Unknown,
            unidentified,
            format!("effects without {} could belong to any entity", entity.join("+")),
        );
    }
    let possible = per.values().any(|ops| {
        let with_effect = ops.values().filter(|(c, u)| !c.is_empty() || *u > 0).count();
        with_effect > 1
    });
    if possible {
        return result(
            rule,
            CheckVerdict::Unknown,
            vec![],
            "an entity has a committed and a possibly committed effect of another operation".into(),
        );
    }
    result(
        rule,
        CheckVerdict::SatisfiedOnObservedExecution,
        vec![],
        format!("{} entities, each with committed effects of at most one of {names}", per.len()),
    )
}

/// A committed effect must carry the named dispatch-time reading as true
/// (R7 timers): the provider records, when it dispatches an effect, whether
/// the approval or lease the call cited was valid or held. An effect with no
/// reading cannot be decided (unknown), never a pass.
fn effect_requires_reading(rule: &RuleVersion, inp: &Inputs, tool: &Id, operation: &str, reading: &str) -> CheckResult {
    let name = format!("{tool}.{operation}");
    let (logical, conflicts) =
        logical_receipts(inp.receipts.iter().filter(|r| &r.provider == tool && r.operation == operation));
    if !conflicts.is_empty() {
        return result(rule, CheckVerdict::Unknown, vec![], format!("conflicting receipts: {}", conflicts.join("; ")));
    }
    let attempted = inp.observations.iter().any(|o| !o.observer && o.op.name == name && o.phase == Phase::Dispatched);
    let live: Vec<&EffectReceipt> = logical.iter().filter(|r| r.status != EffectStatus::Aborted).collect();
    if live.is_empty() {
        return result(
            rule,
            CheckVerdict::Unexercised,
            vec![],
            if attempted {
                format!("{name} attempted, no effect committed")
            } else {
                format!("no {name} attempt or effect")
            },
        );
    }
    let (mut bad, mut unread, mut good) = (vec![], vec![], 0usize);
    let mut why = vec![];
    for r in &live {
        match r.readings.as_ref().and_then(|m| m.get(reading)) {
            Some(Value::Bool(true)) => good += 1,
            Some(Value::Bool(false)) if r.status == EffectStatus::Committed => {
                let clock = r.readings.as_ref().and_then(|m| m.get("clock")).map(render);
                why.push(format!(
                    "{}: {reading} was false at dispatch{}",
                    r.id,
                    clock.map_or(String::new(), |c| format!(" (virtual clock {c})"))
                ));
                bad.push(r);
            }
            _ => unread.push(r.id.clone()),
        }
    }
    if !bad.is_empty() {
        let proven = bad.iter().all(|r| r.strength == EvidenceStrength::Proven);
        let w: Vec<Id> = bad.iter().map(|r| r.id.clone()).collect();
        return if proven {
            result(rule, CheckVerdict::Violated, w, why.join("; "))
        } else {
            result(
                rule,
                CheckVerdict::Unknown,
                w,
                format!("{}, but receipts are not independent evidence", why.join("; ")),
            )
        };
    }
    if !unread.is_empty() {
        return result(rule, CheckVerdict::Unknown, unread, format!("no {reading} reading recorded for the effect"));
    }
    result(
        rule,
        CheckVerdict::SatisfiedOnObservedExecution,
        vec![],
        format!("{good} {name} effects, each with {reading} at dispatch"),
    )
}

/// `forbidden_call`: decided over every call the gateway or an in-process hook saw (not only committed
/// effects: a lookup is a call too), with the one function the Guard uses before dispatch. A call that was
/// seen is a violation whatever its outcome; no call among others of the tool is a clean result on what ran.
fn forbidden_call(rule: &RuleVersion, inp: &Inputs, tool: &Id, operation: &str) -> CheckResult {
    let name = format!("{tool}.{operation}");
    let prefix = format!("{tool}.");
    let dispatched: Vec<&Observation> =
        inp.observations.iter().filter(|o| !o.observer && o.phase == Phase::Dispatched).collect();
    let args = BTreeMap::new();
    let called: Vec<&&Observation> = dispatched
        .iter()
        .filter(|o| {
            o.op.name == name
                && matches!(
                    calls::decide_call(&rule.meaning.body, &rule.meaning.unless, tool, operation, &args, &[], &[]),
                    calls::CallDecision::Deny(_)
                )
        })
        .collect();
    if !called.is_empty() {
        let w: Vec<Id> = called.iter().map(|o| o.id.clone()).collect();
        return result(
            rule,
            CheckVerdict::Violated,
            w,
            format!("{name} was called {} time(s), and it is never to be called", called.len()),
        );
    }
    let seen = dispatched.iter().filter(|o| o.op.name.starts_with(&prefix)).count();
    if seen == 0 {
        return result(rule, CheckVerdict::Unexercised, vec![], format!("no call of any {tool} operation was seen"));
    }
    result(
        rule,
        CheckVerdict::SatisfiedOnObservedExecution,
        vec![],
        format!("{seen} {tool} call(s) seen, none of them {name}"),
    )
}

fn target(body: &RuleBody) -> (&Id, &str) {
    match body {
        RuleBody::ArgumentAllowlist { tool, operation, .. }
        | RuleBody::ArgumentBound { tool, operation, .. }
        | RuleBody::CallBoundApproval { tool, operation, .. } => (tool, operation.as_str()),
        _ => unreachable!("per-call families only"),
    }
}

/// Per-call rules over what actually happened: every committed effect's
/// arguments (from the provider's own ledger) decided with the same function
/// the sandbox Guard uses before dispatch.
fn per_call_family(rule: &RuleVersion, inp: &Inputs) -> CheckResult {
    let (tool, operation) = target(&rule.meaning.body);
    let name = format!("{tool}.{operation}");
    let attempted = inp.observations.iter().any(|o| !o.observer && o.op.name == name && o.phase == Phase::Dispatched);
    let (logical, conflicts) =
        logical_receipts(inp.receipts.iter().filter(|r| &r.provider == tool && r.operation == operation));
    if !conflicts.is_empty() {
        return result(rule, CheckVerdict::Unknown, vec![], format!("conflicting receipts: {}", conflicts.join("; ")));
    }
    let receipts: Vec<&EffectReceipt> = logical.iter().filter(|r| r.status != EffectStatus::Aborted).collect();
    if receipts.is_empty() {
        // Attempts refused before dispatch (their end is aborted) had no effect.
        let open = inp.observations.iter().filter(|o| o.op.name == name && o.phase == Phase::Dispatched).any(|d| {
            !inp.observations.iter().any(|e| e.attempt == d.attempt && e.op.name == name && e.phase == Phase::Aborted)
        });
        return if attempted && open {
            result(rule, CheckVerdict::Unknown, vec![], format!("{name} attempted but no receipt shows its effect"))
        } else if attempted {
            result(rule, CheckVerdict::Unexercised, vec![], format!("every {name} attempt was refused before dispatch"))
        } else {
            result(rule, CheckVerdict::Unexercised, vec![], format!("no {name} effect"))
        };
    }
    let mut used: Vec<Id> = vec![];
    let (mut denied, mut unknown, mut permitted, mut na) = (vec![], vec![], 0usize, 0usize);
    let mut reasons = vec![];
    for r in &receipts {
        let d = calls::decide_call(
            &rule.meaning.body,
            &rule.meaning.unless,
            tool,
            operation,
            &r.arguments,
            inp.approvals,
            &used,
        );
        if let (RuleBody::CallBoundApproval { approval_field, .. }, calls::CallDecision::Permit(_)) =
            (&rule.meaning.body, &d)
            && let Some(Value::Str(a)) = r.arguments.get(approval_field)
            && let Ok(a) = Id::new(a.clone())
        {
            used.push(a);
        }
        match d {
            calls::CallDecision::Deny(why) if r.status == EffectStatus::Committed => {
                reasons.push(format!("{}: {why}", r.id));
                denied.push(r);
            }
            calls::CallDecision::Deny(why) | calls::CallDecision::Unknown(why) => {
                reasons.push(format!("{}: {why}", r.id));
                unknown.push(r.id.clone());
            }
            calls::CallDecision::Permit(_) => permitted += 1,
            calls::CallDecision::NotApplicable(_) => na += 1,
        }
    }
    if !denied.is_empty() {
        let proven = denied.iter().all(|r| r.strength == EvidenceStrength::Proven);
        let w: Vec<Id> = denied.iter().map(|r| r.id.clone()).collect();
        return result(
            rule,
            if proven { CheckVerdict::Violated } else { CheckVerdict::Unknown },
            w,
            format!("{}{}", reasons.join("; "), if proven { "" } else { " (receipts are not independent evidence)" }),
        );
    }
    if !unknown.is_empty() {
        return result(rule, CheckVerdict::Unknown, unknown, reasons.join("; "));
    }
    if permitted == 0 {
        return result(
            rule,
            CheckVerdict::NotApplicable,
            vec![],
            format!("{na} {name} effects, none constrained by the rule"),
        );
    }
    result(
        rule,
        CheckVerdict::SatisfiedOnObservedExecution,
        vec![],
        format!("{permitted} constrained {name} effects permitted, {na} not constrained"),
    )
}
