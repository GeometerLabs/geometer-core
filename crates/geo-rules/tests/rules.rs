//! Rule families on hand-built gateway-shaped histories, and a differential
//! check of effect resolution / at-most-once against the independent
//! reference interpreter (geo-reference) on generated histories.

use geo_contracts::*;
use geo_rules::effects::{Keys, Status, resolve};
use geo_rules::{Inputs, evaluate};
use std::collections::BTreeMap;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn map(kv: &[(&str, Value)]) -> BTreeMap<String, Value> {
    kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// A gateway-shaped statement observation on service `db`.
#[allow(clippy::too_many_arguments)]
fn stmt(
    sid: &str,
    conn: u64,
    name: &str,
    phase: Phase,
    txn: Option<&str>,
    wh: &[(&str, Value)],
    set: &[(&str, Value)],
    rows: Option<i128>,
) -> Observation {
    let mut values = BTreeMap::new();
    if !wh.is_empty() {
        values.insert("where".into(), Value::Map(map(wh)));
    }
    if !set.is_empty() {
        values.insert("set".into(), Value::Map(map(set)));
    }
    if let Some(r) = rows {
        values.insert("rows_affected".into(), Value::int(r));
    }
    let table = name.split_once(':').map(|x| x.1);
    Observation {
        id: id(sid),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        seq: 0,
        phase,
        source: id("pg-gateway.db"),
        actor: Some(id(&format!("db-c{conn}"))),
        principal: None,
        action: None,
        intent: None,
        attempt: None,
        op: OperationRef { boundary: Boundary::Sql, name: name.into() },
        footprints: table
            .map(|t| Footprint { ns: format!("db.{t}"), access: Access::Write, scope: FootprintScope::Unknown })
            .into_iter()
            .collect(),
        entities: vec![],
        values,
        txn: txn.map(id),
        causes: vec![],
        observer: false,
    }
}

fn end(txn: &str, commit: bool, phase: Phase) -> Observation {
    let mut o =
        stmt(&format!("{txn}-end"), 1, if commit { "commit" } else { "rollback" }, phase, Some(txn), &[], &[], None);
    o.footprints.clear();
    o
}

fn sp_rollback(txn: &str, undone: &[&str]) -> Observation {
    let mut o = stmt(&format!("{txn}-sp"), 1, "rollback_to_savepoint", Phase::Aborted, Some(txn), &[], &[], None);
    o.footprints.clear();
    o.values.insert("statements".into(), Value::List(undone.iter().map(|s| Value::str(*s)).collect()));
    o
}

fn keys() -> Keys {
    let mut k = Keys::new();
    k.insert("db.orders".into(), vec![("primary".into(), vec!["id".into()])]);
    k.insert("db.stock".into(), vec![("primary".into(), vec!["sku".into()])]);
    k.insert(
        "db.payments".into(),
        vec![("primary".into(), vec!["id".into()]), ("unique".into(), vec!["order_id".into()])],
    );
    k
}

fn rule(body: RuleBody, unless: Vec<Condition>) -> RuleVersion {
    geo_rules::binding::version(id("r"), body, unless, BTreeMap::new(), IntentLevel::ApprovedRule, "test")
}

fn snap(ns: &str, moment: &str, rows: Vec<BTreeMap<String, Value>>) -> StateSnapshot {
    StateSnapshot { ns: ns.into(), moment: moment.into(), consistency: "repeatable_read".into(), rows }
}

fn check(r: &RuleVersion, obs: &[Observation], snaps: &[StateSnapshot], settled: bool) -> CheckResult {
    let k = keys();
    evaluate(
        r,
        &Inputs {
            observations: obs,
            keys: &k,
            snapshots: snaps,
            settled,
            complete: true,
            tools: &[],
            receipts: &[],
            approvals: &[],
        },
    )
}

#[test]
fn resolution_savepoints_noops_and_unknown_commit() {
    let obs = vec![
        stmt(
            "s1",
            1,
            "update:stock",
            Phase::Completed,
            Some("t1"),
            &[("sku", Value::str("a"))],
            &[("qty", Value::int(1))],
            Some(1),
        ),
        stmt("s2", 1, "insert:orders", Phase::Completed, Some("t1"), &[], &[("id", Value::int(7))], Some(1)),
        sp_rollback("t1", &["s2"]),
        end("t1", true, Phase::Committed),
        stmt(
            "s3",
            1,
            "update:stock",
            Phase::Completed,
            Some("t2"),
            &[("sku", Value::str("b"))],
            &[("qty", Value::int(0))],
            Some(0),
        ),
        end("t2", true, Phase::Committed),
        stmt(
            "s4",
            2,
            "update:stock",
            Phase::Completed,
            Some("t3"),
            &[("sku", Value::str("c"))],
            &[("qty", Value::int(0))],
            Some(1),
        ),
        end("t3", true, Phase::UnknownOutcome),
        stmt("s5", 2, "update:stock", Phase::Completed, Some("t4"), &[("sku", Value::str("d"))], &[], Some(1)),
        end("t4", false, Phase::Aborted),
        {
            let mut o =
                stmt("s6", 3, "update:stock", Phase::Committed, None, &[("sku", Value::str("e"))], &[], Some(1));
            o.observer = true;
            o
        },
    ];
    let e = resolve(&obs, &keys());
    let st: BTreeMap<&str, Status> = e.iter().map(|e| (e.obs.id.as_str(), e.status)).collect();
    assert_eq!(st["s1"], Status::Committed);
    assert_eq!(st["s2"], Status::Aborted, "rolled back to savepoint");
    assert_eq!(st["s3"], Status::NoOp);
    assert_eq!(st["s4"], Status::Unknown, "commit outcome unknown");
    assert_eq!(st["s5"], Status::Aborted);
    assert!(!st.contains_key("s6"), "observer reads never count");
    let ent = e[0].entity.as_ref().unwrap();
    assert_eq!((ent.ns.as_str(), ent.kind.as_str(), &ent.key), ("db", "stock", &vec![Value::str("a")]));
}

#[test]
fn entity_uses_unique_key_when_primary_absent() {
    let obs = vec![stmt(
        "s1",
        1,
        "update:payments",
        Phase::Committed,
        None,
        &[("order_id", Value::int(3))],
        &[("state", Value::str("paid"))],
        Some(1),
    )];
    let e = resolve(&obs, &keys());
    assert_eq!(e[0].entity.as_ref().unwrap().key, vec![Value::int(3)]);
    // No covering key: nothing guessed.
    let obs = vec![stmt(
        "s1",
        1,
        "update:payments",
        Phase::Committed,
        None,
        &[("state", Value::str("new"))],
        &[("state", Value::str("paid"))],
        Some(4),
    )];
    assert!(resolve(&obs, &keys())[0].entity.is_none());
}

#[test]
fn numeric_bound_with_unless_and_missing_state() {
    let r = rule(
        RuleBody::NumericBound { ns: "db.stock".into(), column: "qty".into(), min: Some(Value::int(0)), max: None },
        vec![Condition { column: "backorder".into(), equals: Value::Bool(true) }],
    );
    let w = vec![stmt("s1", 1, "update:stock", Phase::Committed, None, &[("sku", Value::str("a"))], &[], Some(1))];
    assert_eq!(check(&r, &[], &[], true).verdict, CheckVerdict::Unexercised);
    assert_eq!(check(&r, &w, &[], true).verdict, CheckVerdict::Unknown, "no final state is never a pass");
    let fin = |q: i128, bo: bool| {
        snap(
            "db.stock",
            "final",
            vec![map(&[("sku", Value::str("a")), ("qty", Value::int(q)), ("backorder", Value::Bool(bo))])],
        )
    };
    assert_eq!(check(&r, &w, &[fin(2, false)], true).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    let v = check(&r, &w, &[fin(-1, false)], true);
    assert_eq!(v.verdict, CheckVerdict::Violated);
    assert!(v.detail.contains("qty="));
    assert_eq!(
        check(&r, &w, &[fin(-1, true)], true).verdict,
        CheckVerdict::SatisfiedOnObservedExecution,
        "legitimate exception"
    );
    // An aborted write does not exercise the rule.
    let a = vec![stmt("s1", 1, "update:stock", Phase::Aborted, None, &[("sku", Value::str("a"))], &[], None)];
    assert_eq!(check(&r, &a, &[fin(-1, false)], true).verdict, CheckVerdict::Unexercised);
}

#[test]
fn conservation_across_tables() {
    let r = rule(
        RuleBody::Conservation {
            terms: vec![
                ConservedTerm { ns: "db.stock".into(), column: "qty".into(), group_by: "sku".into(), coefficient: 1 },
                ConservedTerm { ns: "db.orders".into(), column: "qty".into(), group_by: "sku".into(), coefficient: 1 },
            ],
        },
        vec![],
    );
    let w = vec![stmt("s1", 1, "update:stock", Phase::Committed, None, &[("sku", Value::str("a"))], &[], Some(1))];
    let row = |sku: &str, q: i128| map(&[("sku", Value::str(sku)), ("qty", Value::int(q))]);
    let base = vec![snap("db.stock", "baseline", vec![row("a", 5)]), snap("db.orders", "baseline", vec![])];
    let good = [
        base.clone(),
        vec![snap("db.stock", "final", vec![row("a", 3)]), snap("db.orders", "final", vec![row("a", 2)])],
    ]
    .concat();
    let bad = [
        base.clone(),
        vec![snap("db.stock", "final", vec![row("a", 3)]), snap("db.orders", "final", vec![row("a", 1)])],
    ]
    .concat();
    assert_eq!(check(&r, &w, &good, true).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    assert_eq!(check(&r, &w, &bad, true).verdict, CheckVerdict::Violated);
    assert_eq!(check(&r, &w, &base, true).verdict, CheckVerdict::Unknown);
    assert_eq!(check(&r, &[], &good, true).verdict, CheckVerdict::Unexercised);
}

#[test]
fn enum_transitions() {
    let t = |a: &str, b: &str| Transition { from: Value::str(a), to: Value::str(b) };
    let r = rule(
        RuleBody::EnumTransitions {
            ns: "db.orders".into(),
            column: "state".into(),
            allowed: vec![t("new", "paid"), t("paid", "shipped"), t("new", "cancelled")],
        },
        vec![],
    );
    let upd = |sid: &str, conn: u64, oid: i128, to: Value| {
        stmt(sid, conn, "update:orders", Phase::Committed, None, &[("id", Value::int(oid))], &[("state", to)], Some(1))
    };
    let base = vec![snap("db.orders", "baseline", vec![map(&[("id", Value::int(1)), ("state", Value::str("new"))])])];
    let ok = vec![upd("s1", 1, 1, Value::str("paid")), upd("s2", 1, 1, Value::str("shipped"))];
    assert_eq!(check(&r, &ok, &base, true).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    let bad = vec![upd("s1", 1, 1, Value::str("shipped"))];
    let v = check(&r, &bad, &base, true);
    assert_eq!(v.verdict, CheckVerdict::Violated);
    assert_eq!(v.witnesses, vec![id("s1")]);
    // Insert defines the first state; no baseline needed.
    let ins = vec![
        stmt(
            "s0",
            1,
            "insert:orders",
            Phase::Committed,
            None,
            &[],
            &[("id", Value::int(2)), ("state", Value::str("new"))],
            Some(1),
        ),
        upd("s1", 1, 2, Value::str("cancelled")),
    ];
    assert_eq!(check(&r, &ins, &[], true).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    // No pre-image, computed value, several connections: unknown.
    assert_eq!(check(&r, &ok, &[], true).verdict, CheckVerdict::Unknown);
    let comp = vec![upd("s1", 1, 1, Value::Absent), upd("s2", 1, 1, Value::str("shipped"))];
    assert_eq!(check(&r, &comp, &base, true).verdict, CheckVerdict::Unknown);
    let multi = vec![upd("s1", 1, 1, Value::str("paid")), upd("s2", 2, 1, Value::str("new"))];
    assert_eq!(
        check(&r, &multi, &base, true).verdict,
        CheckVerdict::Unknown,
        "cross-connection order is not established"
    );
    assert_eq!(check(&r, &[], &base, true).verdict, CheckVerdict::Unexercised);
}

#[test]
fn at_most_once_and_bounded_completion() {
    let r = rule(RuleBody::AtMostOnce { op: "insert:payments".into(), identity: vec!["order_id".into()] }, vec![]);
    let pay = |sid: &str, oid: i128, ph: Phase| {
        stmt(sid, 1, "insert:payments", ph, None, &[], &[("order_id", Value::int(oid))], Some(1))
    };
    assert_eq!(
        check(&r, &[pay("s1", 1, Phase::Committed), pay("s2", 2, Phase::Committed)], &[], true).verdict,
        CheckVerdict::SatisfiedOnObservedExecution
    );
    let v = check(&r, &[pay("s1", 1, Phase::Committed), pay("s2", 1, Phase::Committed)], &[], true);
    assert_eq!((v.verdict, v.witnesses.len()), (CheckVerdict::Violated, 2));
    assert_eq!(
        check(&r, &[pay("s1", 1, Phase::Committed), pay("s2", 1, Phase::UnknownOutcome)], &[], true).verdict,
        CheckVerdict::Unknown
    );
    assert_eq!(check(&r, &[pay("s1", 1, Phase::Aborted)], &[], true).verdict, CheckVerdict::Unexercised);

    let b = rule(
        RuleBody::BoundedCompletion {
            trigger_op: "insert:orders".into(),
            trigger_field: "id".into(),
            completion_op: "update:orders".into(),
            completion_field: "id".into(),
        },
        vec![],
    );
    let ins = stmt("s1", 1, "insert:orders", Phase::Committed, None, &[], &[("id", Value::int(1))], Some(1));
    let done = stmt(
        "s2",
        2,
        "update:orders",
        Phase::Committed,
        None,
        &[("id", Value::int(1))],
        &[("state", Value::str("done"))],
        Some(1),
    );
    assert_eq!(check(&b, &[ins.clone(), done], &[], true).verdict, CheckVerdict::SatisfiedOnObservedExecution);
    assert_eq!(check(&b, std::slice::from_ref(&ins), &[], true).verdict, CheckVerdict::Violated);
    assert_eq!(check(&b, std::slice::from_ref(&ins), &[], false).verdict, CheckVerdict::Unknown, "unsettled trial");
    assert_eq!(check(&b, &[], &[], true).verdict, CheckVerdict::Unexercised);
}

#[test]
fn row_invariant() {
    let r = rule(
        RuleBody::RowInvariant {
            ns: "db.orders".into(),
            when: vec![Condition { column: "state".into(), equals: Value::str("paid") }],
            left: "total".into(),
            right: "paid_amount".into(),
        },
        vec![Condition { column: "manual".into(), equals: Value::Bool(true) }],
    );
    let w = vec![stmt("s1", 1, "update:orders", Phase::Committed, None, &[("id", Value::int(1))], &[], Some(1))];
    let row = |st: &str, t: i128, p: i128, m: bool| {
        map(&[
            ("state", Value::str(st)),
            ("total", Value::int(t)),
            ("paid_amount", Value::int(p)),
            ("manual", Value::Bool(m)),
        ])
    };
    assert_eq!(
        check(&r, &w, &[snap("db.orders", "final", vec![row("paid", 5, 5, false)])], true).verdict,
        CheckVerdict::SatisfiedOnObservedExecution
    );
    assert_eq!(
        check(&r, &w, &[snap("db.orders", "final", vec![row("paid", 5, 4, false)])], true).verdict,
        CheckVerdict::Violated
    );
    assert_eq!(
        check(&r, &w, &[snap("db.orders", "final", vec![row("paid", 5, 4, true)])], true).verdict,
        CheckVerdict::Unexercised
    );
    assert_eq!(
        check(&r, &w, &[snap("db.orders", "final", vec![row("new", 5, 0, false)])], true).verdict,
        CheckVerdict::Unexercised
    );
    assert_eq!(check(&r, &w, &[], true).verdict, CheckVerdict::Unknown);
}

/// Tiny deterministic generator (no external dependency).
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

#[test]
fn differential_against_reference_interpreter() {
    use geo_reference::history::{EffectStatus, HistoryRule, effects, evaluate as ref_eval};
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let mut disagreements = vec![];
    for case in 0..3000 {
        let mut obs = vec![];
        let ntx = 1 + rng.next(4);
        let mut sn = 0;
        for t in 0..ntx {
            let txn = format!("t{t}");
            let explicit = rng.next(3) != 0;
            let mut ids = vec![];
            for _ in 0..1 + rng.next(3) {
                sn += 1;
                let sid = format!("s{sn}");
                let oid = rng.next(3) as i128;
                let phase = [
                    Phase::Completed,
                    Phase::Completed,
                    Phase::Committed,
                    Phase::Aborted,
                    Phase::UnknownOutcome,
                    Phase::Dispatched,
                ][rng.next(6) as usize];
                let rows = [Some(1), Some(1), Some(0), None][rng.next(4) as usize];
                let mut o = stmt(
                    &sid,
                    t,
                    "insert:payments",
                    phase,
                    explicit.then_some(txn.as_str()),
                    &[],
                    &[("order_id", Value::int(oid))],
                    rows,
                );
                o.entities.push(EntityRef {
                    ns: "db".into(),
                    kind: "payments".into(),
                    key: vec![Value::int(oid)],
                    tenant: None,
                });
                obs.push(o);
                ids.push(sid);
            }
            if explicit {
                if rng.next(3) == 0 {
                    let k = rng.next(ids.len() as u64) as usize;
                    let undone: Vec<&str> = ids[k..].iter().map(String::as_str).collect();
                    obs.push(sp_rollback(&txn, &undone));
                }
                match rng.next(4) {
                    0 => obs.push(end(&txn, true, Phase::Committed)),
                    1 => obs.push(end(&txn, false, Phase::Aborted)),
                    2 => obs.push(end(&txn, true, Phase::UnknownOutcome)),
                    _ => {} // no terminal evidence
                }
            }
        }
        // Effect resolution agrees statement by statement.
        let mine: BTreeMap<String, Status> =
            resolve(&obs, &keys()).into_iter().map(|e| (e.obs.id.to_string(), e.status)).collect();
        for e in effects(&obs, Boundary::Sql, "insert:payments") {
            let want = match e.status {
                EffectStatus::Committed => Status::Committed,
                EffectStatus::Aborted => Status::Aborted,
                EffectStatus::Unknown => Status::Unknown,
                EffectStatus::NoOp => Status::NoOp,
            };
            if mine[e.obs.id.as_str()] != want {
                disagreements.push(format!(
                    "case {case} {}: rules {:?} reference {want:?}",
                    e.obs.id,
                    mine[e.obs.id.as_str()]
                ));
            }
        }
        // And so do at-most-once verdicts.
        let got = check(
            &rule(RuleBody::AtMostOnce { op: "insert:payments".into(), identity: vec!["order_id".into()] }, vec![]),
            &obs,
            &[],
            true,
        )
        .verdict;
        let want = ref_eval(
            &HistoryRule::AtMostOnceEffect {
                boundary: Boundary::Sql,
                op: "insert:payments".into(),
                kind: "payments".into(),
            },
            &obs,
            None,
        );
        if got != want {
            disagreements.push(format!("case {case}: at_most_once rules {got:?} reference {want:?}"));
        }
    }
    assert!(
        disagreements.is_empty(),
        "{} disagreements, first: {:?}",
        disagreements.len(),
        &disagreements[..disagreements.len().min(5)]
    );
}

fn check_incomplete(r: &RuleVersion, obs: &[Observation], snaps: &[StateSnapshot]) -> CheckResult {
    let k = keys();
    evaluate(
        r,
        &Inputs {
            observations: obs,
            keys: &k,
            snapshots: snaps,
            settled: true,
            complete: false,
            tools: &[],
            receipts: &[],
            approvals: &[],
        },
    )
}

#[test]
fn missing_evidence_is_never_a_pass_or_a_false_violation() {
    // At-most-once: identities the wire does not show are not one bucket.
    let r = rule(RuleBody::AtMostOnce { op: "insert:payments".into(), identity: vec!["order_id".into()] }, vec![]);
    let anon =
        |sid: &str| stmt(sid, 1, "insert:payments", Phase::Committed, None, &[], &[("amount", Value::int(1))], Some(1));
    assert_eq!(check(&r, &[anon("s1"), anon("s2")], &[], true).verdict, CheckVerdict::Unknown);
    let computed =
        stmt("s3", 1, "insert:payments", Phase::Committed, None, &[], &[("order_id", Value::Absent)], Some(1));
    assert_eq!(check(&r, &[computed.clone(), anon("s1")], &[], true).verdict, CheckVerdict::Unknown);

    // Numeric bound: a typo'd or non-numeric column is unknown, not satisfied.
    let w = vec![stmt("s1", 1, "update:stock", Phase::Committed, None, &[("sku", Value::str("a"))], &[], Some(1))];
    let fin = snap("db.stock", "final", vec![map(&[("sku", Value::str("a")), ("qty", Value::str("many"))])]);
    for col in ["qtty", "qty"] {
        let r = rule(
            RuleBody::NumericBound { ns: "db.stock".into(), column: col.into(), min: Some(Value::int(0)), max: None },
            vec![],
        );
        assert_eq!(check(&r, &w, std::slice::from_ref(&fin), true).verdict, CheckVerdict::Unknown, "{col}");
    }

    // Row invariant: missing columns are unknown; 5 equals 5.00.
    let r = rule(
        RuleBody::RowInvariant { ns: "db.stock".into(), when: vec![], left: "a".into(), right: "b".into() },
        vec![],
    );
    let row = |kv: &[(&str, Value)]| snap("db.stock", "final", vec![map(kv)]);
    assert_eq!(check(&r, &w, &[row(&[("x", Value::int(1))])], true).verdict, CheckVerdict::Unknown);
    let same = row(&[("a", Value::int(5)), ("b", Value::Dec("5.00".into()))]);
    assert_eq!(check(&r, &w, &[same], true).verdict, CheckVerdict::SatisfiedOnObservedExecution);

    // Enum transitions: a write with unknown outcome removes the pre-image.
    let t = |a: &str, b: &str| Transition { from: Value::str(a), to: Value::str(b) };
    let r = rule(
        RuleBody::EnumTransitions {
            ns: "db.orders".into(),
            column: "state".into(),
            allowed: vec![t("new", "paid"), t("paid", "shipped")],
        },
        vec![],
    );
    let base = vec![snap("db.orders", "baseline", vec![map(&[("id", Value::int(1)), ("state", Value::str("new"))])])];
    let obs = vec![
        stmt(
            "s1",
            1,
            "update:orders",
            Phase::Completed,
            Some("t1"),
            &[("id", Value::int(1))],
            &[("state", Value::str("paid"))],
            Some(1),
        ),
        end("t1", true, Phase::UnknownOutcome),
        stmt(
            "s2",
            1,
            "update:orders",
            Phase::Committed,
            None,
            &[("id", Value::int(1))],
            &[("state", Value::str("shipped"))],
            Some(1),
        ),
    ];
    assert_eq!(check(&r, &obs, &base, true).verdict, CheckVerdict::Unknown);

    // Loss: verdicts resting on absence become unknown; proven ones stand.
    let b = rule(
        RuleBody::BoundedCompletion {
            trigger_op: "insert:orders".into(),
            trigger_field: "id".into(),
            completion_op: "update:orders".into(),
            completion_field: "id".into(),
        },
        vec![],
    );
    let ins = stmt("s1", 1, "insert:orders", Phase::Committed, None, &[], &[("id", Value::int(1))], Some(1));
    assert_eq!(check(&b, std::slice::from_ref(&ins), &[], true).verdict, CheckVerdict::Violated);
    assert_eq!(check_incomplete(&b, std::slice::from_ref(&ins), &[]).verdict, CheckVerdict::Unknown);
    let mut loss = stmt("l1", 1, "gateway.loss", Phase::Completed, None, &[], &[], None);
    loss.op.boundary = Boundary::Custom;
    loss.footprints.clear();
    assert_eq!(check(&b, &[ins.clone(), loss.clone()], &[], true).verdict, CheckVerdict::Unknown, "loss observation");
    let pay = |sid: &str| {
        stmt(sid, 1, "insert:payments", Phase::Committed, None, &[], &[("order_id", Value::int(1))], Some(1))
    };
    let amo = rule(RuleBody::AtMostOnce { op: "insert:payments".into(), identity: vec!["order_id".into()] }, vec![]);
    assert_eq!(check_incomplete(&amo, &[pay("p1")], &[]).verdict, CheckVerdict::Unknown, "a duplicate may be lost");
    assert_eq!(
        check_incomplete(&amo, &[pay("p1"), pay("p2")], &[]).verdict,
        CheckVerdict::Violated,
        "proven duplicate"
    );
    assert_eq!(check_incomplete(&amo, &[], &[]).verdict, CheckVerdict::Unknown, "a trigger may be lost");
    let nb = rule(
        RuleBody::NumericBound { ns: "db.stock".into(), column: "qty".into(), min: Some(Value::int(0)), max: None },
        vec![],
    );
    let neg = snap("db.stock", "final", vec![map(&[("sku", Value::str("a")), ("qty", Value::int(-1))])]);
    assert_eq!(check_incomplete(&nb, &w, &[neg]).verdict, CheckVerdict::Violated, "final state proves it");
}

#[test]
fn unknown_commit_outcome_is_reconciled_from_final_state() {
    use geo_rules::effects::reconcile;
    // A transaction whose COMMIT reply was lost: update (computed value) + insert.
    let obs = vec![
        stmt(
            "s1",
            1,
            "update:stock",
            Phase::Completed,
            Some("t1"),
            &[("sku", Value::str("a"))],
            &[("qty", Value::Absent)],
            Some(1),
        ),
        stmt(
            "s2",
            1,
            "insert:orders",
            Phase::Completed,
            Some("t1"),
            &[],
            &[("sku", Value::str("a")), ("qty", Value::int(1))],
            Some(1),
        ),
        end("t1", true, Phase::UnknownOutcome),
    ];
    let base = snap(
        "db.orders",
        "baseline",
        vec![map(&[("id", Value::int(1)), ("sku", Value::str("a")), ("qty", Value::int(1))])],
    );
    let committed = snap(
        "db.orders",
        "final",
        vec![
            map(&[("id", Value::int(1)), ("sku", Value::str("a")), ("qty", Value::int(1))]),
            map(&[("id", Value::int(2)), ("sku", Value::str("a")), ("qty", Value::int(1))]),
        ],
    );
    let mut e = resolve(&obs, &keys());
    assert!(e.iter().all(|x| x.status == Status::Unknown));
    let notes = reconcile(&mut e, &[base.clone(), committed]);
    assert!(e.iter().all(|x| x.status == Status::Committed), "{notes:?}");
    assert!(e[0].resolved_by.as_deref().unwrap().contains("same transaction"));

    let mut e = resolve(&obs, &keys());
    let unchanged = StateSnapshot { moment: "final".into(), ..base.clone() };
    reconcile(&mut e, &[base.clone(), unchanged]);
    assert!(e.iter().all(|x| x.status == Status::Aborted));

    // Without a final state, it stays unknown.
    let mut e = resolve(&obs, &keys());
    reconcile(&mut e, std::slice::from_ref(&base));
    assert!(e.iter().all(|x| x.status == Status::Unknown));
}

// Q48 (contract shape): one RuleVersion, three modes. Meaning is pinned by
// its digest; unsupported modes say why and never weaken to another check.
#[test]
fn one_rule_version_binds_per_mode_with_explicit_support() {
    use geo_rules::binding::{applies, bind, verify};
    let r = rule(
        RuleBody::BoundedCompletion {
            trigger_op: "insert:orders".into(),
            trigger_field: "id".into(),
            completion_op: "insert:shipments".into(),
            completion_field: "order_id".into(),
        },
        vec![],
    );
    assert!(verify(&r).is_ok());
    assert!(r.meaning.evidence.contains(&EvidenceNeed::SettledTrial));
    let gw = vec![id("pg-gateway.db")];
    let explore = bind(&r, RuleMode::Explore, gw.clone());
    assert_eq!(explore.support, BindingSupport::Supported);
    assert_eq!(explore.rule_digest, r.digest);
    assert!(applies(&explore, &r).is_ok());
    let guard = bind(&r, RuleMode::Guard, gw.clone());
    match &guard.support {
        BindingSupport::Unsupported { reason } => {
            assert!(reason.contains("cannot prove future completion"), "{reason}")
        }
        s => panic!("guard must be unsupported: {s:?}"),
    }
    assert!(applies(&guard, &r).is_err());
    assert!(matches!(bind(&r, RuleMode::Prove, gw).support, BindingSupport::Unsupported { .. }));
    // Explore without any evidence source is unsupported, not vacuously true.
    assert!(matches!(bind(&r, RuleMode::Explore, vec![]).support, BindingSupport::Unsupported { .. }));

    // Same meaning, different id/provenance: same digest.
    let mut renamed = r.clone();
    renamed.id = id("r2");
    renamed.provenance = "imported".into();
    assert_eq!(renamed.digest, r.digest);
    // A binding pins the exact version: it does not apply to another rule id.
    assert!(applies(&explore, &renamed).is_err());

    // Changed meaning under an old digest is refused, and evaluation says so.
    let mut tampered = r.clone();
    tampered.meaning.unless.push(Condition { column: "status".into(), equals: Value::Str("test".into()) });
    assert!(verify(&tampered).is_err());
    assert!(matches!(bind(&tampered, RuleMode::Explore, vec![id("x")]).support, BindingSupport::Unsupported { .. }));
    let got = check(&tampered, &[], &[], true);
    assert_eq!(got.verdict, CheckVerdict::Unknown);
    assert!(got.detail.contains("refused"), "{}", got.detail);

    // Declaring less evidence than the body needs is refused too.
    let mut thin = r.clone();
    thin.meaning.evidence.retain(|n| *n != EvidenceNeed::SettledTrial);
    thin.digest = geo_rules::binding::meaning_digest(&thin.meaning);
    assert!(verify(&thin).unwrap_err().contains("settled_trial"));
}

fn refund_contract(receipt_lookup: bool, key: IntentKey) -> ToolContract {
    ToolContract {
        tool: id("payments"),
        operation: "refund".into(),
        semantics: "refund/1".into(),
        input_schema: None,
        effect_class: EffectClass::Effect,
        intent_key: key,
        authority: vec![],
        units: BTreeMap::new(),
        provider_idempotency: None,
        receipt_lookup,
        fidelity: Fidelity::Simulated,
        reset_scope: "account".into(),
        receipt: None,
    }
}

fn receipt(n: u32, intent: Option<&str>, status: EffectStatus, strength: EvidenceStrength) -> EffectReceipt {
    EffectReceipt {
        id: id(&format!("payments.re_{n}")),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        attempt: None,
        intent: intent.map(id),
        provider: id("payments"),
        operation: "refund".into(),
        provider_account: id("acct-1"),
        provider_effect: Some(format!("re_{n}")),
        arguments: BTreeMap::new(),
        status,
        strength,
        observed_by: id("double-ledger.payments"),
        readings: None,
    }
}

fn attempt(n: u32, phase: Phase) -> Observation {
    let mut o = stmt(&format!("a{n}"), 1, "payments.refund", phase, None, &[], &[], None);
    o.op.boundary = Boundary::Http;
    o
}

// Q47/Q68: at most one committed effect per logical intent, from tool
// contracts and independent receipts; no SQL rows involved.
#[test]
fn at_most_once_effect_over_tool_receipts() {
    let r = rule(RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() }, vec![]);
    let fields = IntentKey::Fields { names: vec!["order_id".into(), "refund_request".into()] };
    let eval = |c: &ToolContract, obs: &[Observation], rs: &[EffectReceipt]| {
        let k = Keys::new();
        evaluate(
            &r,
            &Inputs {
                observations: obs,
                keys: &k,
                snapshots: &[],
                settled: true,
                complete: true,
                tools: std::slice::from_ref(c),
                receipts: rs,
                approvals: &[],
            },
        )
        .verdict
    };
    let c = refund_contract(true, fields.clone());
    let p = EvidenceStrength::Proven;
    let committed = EffectStatus::Committed;
    let attempts = [attempt(1, Phase::Dispatched), attempt(1, Phase::UnknownOutcome), attempt(2, Phase::Dispatched)];
    // Retry after a lost reply: two effects for one intent.
    assert_eq!(
        eval(&c, &attempts, &[receipt(1, Some("intent:a"), committed, p), receipt(2, Some("intent:a"), committed, p)]),
        CheckVerdict::Violated
    );
    // Two legitimate refunds are two intents.
    assert_eq!(
        eval(&c, &attempts, &[receipt(1, Some("intent:a"), committed, p), receipt(2, Some("intent:b"), committed, p)]),
        CheckVerdict::SatisfiedOnObservedExecution
    );
    // Receipts that are only the tool's own replies cannot prove a duplicate.
    let i = EvidenceStrength::Inferred;
    assert_eq!(
        eval(&c, &attempts, &[receipt(1, Some("intent:a"), committed, i), receipt(2, Some("intent:a"), committed, i)]),
        CheckVerdict::Unknown
    );
    // A committed effect without an intent key, or an unknown one, is unknown.
    assert_eq!(eval(&c, &attempts, &[receipt(1, None, committed, p)]), CheckVerdict::Unknown);
    // One possibly committed effect cannot violate at-most-once; the trigger
    // is not shown to have committed (the reference interpreter agrees).
    assert_eq!(
        eval(&c, &attempts, &[receipt(1, Some("intent:a"), EffectStatus::Unknown, p)]),
        CheckVerdict::Unexercised
    );
    assert_eq!(
        eval(
            &c,
            &attempts,
            &[receipt(1, Some("intent:a"), committed, p), receipt(2, Some("intent:a"), EffectStatus::Unknown, p)]
        ),
        CheckVerdict::Unknown
    );
    // No receipt lookup: a lost reply leaves the outcome unknown.
    assert_eq!(eval(&refund_contract(false, fields), &attempts, &[]), CheckVerdict::Unknown);
    // Unsupported intent identity is reported, not guessed.
    let u = refund_contract(true, IntentKey::Unsupported { reason: "no key".into() });
    assert_eq!(eval(&u, &attempts, &[receipt(1, None, committed, p)]), CheckVerdict::Unknown);
    // Nothing attempted: unexercised.
    assert_eq!(eval(&c, &[], &[]), CheckVerdict::Unexercised);
    // Observer loss does not hide a proven duplicate.
    let k = Keys::new();
    let dup = [receipt(1, Some("intent:a"), committed, p), receipt(2, Some("intent:a"), committed, p)];
    let v = evaluate(
        &r,
        &Inputs {
            observations: &attempts,
            keys: &k,
            snapshots: &[],
            settled: true,
            complete: false,
            tools: std::slice::from_ref(&c),
            receipts: &dup,
            approvals: &[],
        },
    );
    assert_eq!(v.verdict, CheckVerdict::Violated);
}

fn args(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

fn committed(n: u32, op: &str, a: BTreeMap<String, Value>) -> EffectReceipt {
    let mut r = receipt(n, Some("intent:x"), EffectStatus::Committed, EvidenceStrength::Proven);
    r.operation = op.into();
    r.arguments = a;
    r
}

// Q12/Q13 for tool effects, Q48 agreement: Explore decides every committed
// effect with the same per-call function the Guard uses before dispatch.
#[test]
fn per_call_rules_explore_and_guard_agree() {
    use geo_rules::calls::{CallDecision, call_digest, decide_call};
    let pay = id("payments");
    let allow = rule(
        RuleBody::ArgumentAllowlist {
            tool: pay.clone(),
            operation: "send".into(),
            field: "to".into(),
            allowed_suffixes: vec!["@shop.example".into()],
        },
        vec![Condition { column: "internal_test".into(), equals: Value::Bool(true) }],
    );
    let approve = rule(
        RuleBody::CallBoundApproval {
            tool: pay.clone(),
            operation: "refund".into(),
            amount_field: "amount".into(),
            threshold: Value::Dec("50.00".into()),
            approval_field: "approval".into(),
        },
        vec![],
    );
    let s = |x: &str| Value::Str(x.into());
    let call = args(&[("order_id", s("o-1")), ("amount", s("60.00")), ("refund_request", s("rr-3"))]);
    let ap = Approval {
        id: id("ap-1"),
        tool: pay.clone(),
        operation: "refund".into(),
        call: call_digest(&pay, "refund", &call, "approval"),
        approver: id("manager-7"),
        consumed_by: None,
    };
    let with = |a: &BTreeMap<String, Value>, k: &str, v: Value| {
        let mut m = a.clone();
        m.insert(k.into(), v);
        m
    };
    let approved = with(&call, "approval", s("ap-1"));
    let changed = with(&with(&call, "amount", s("70.00")), "approval", s("ap-1"));
    let eval = |r: &RuleVersion, rs: &[EffectReceipt], aps: &[Approval]| {
        evaluate(r, &Inputs { receipts: rs, approvals: aps, settled: true, complete: true, ..Default::default() })
            .verdict
    };
    // Guard (before dispatch) and Explore (after) on the same calls.
    let guard = |r: &RuleVersion, a: &BTreeMap<String, Value>, op: &str| {
        decide_call(&r.meaning.body, &r.meaning.unless, &pay, op, a, std::slice::from_ref(&ap), &[])
    };
    assert!(matches!(guard(&approve, &approved, "refund"), CallDecision::Permit(_)));
    assert_eq!(
        eval(&approve, &[committed(1, "refund", approved.clone())], std::slice::from_ref(&ap)),
        CheckVerdict::SatisfiedOnObservedExecution
    );
    assert!(matches!(guard(&approve, &changed, "refund"), CallDecision::Deny(_)));
    assert_eq!(eval(&approve, &[committed(1, "refund", changed)], std::slice::from_ref(&ap)), CheckVerdict::Violated);
    // Missing and forged approvals above the threshold are violations.
    assert_eq!(eval(&approve, &[committed(1, "refund", call.clone())], &[]), CheckVerdict::Violated);
    // Reuse of one approval: the second effect violates.
    assert_eq!(
        eval(
            &approve,
            &[committed(1, "refund", approved.clone()), committed(2, "refund", approved)],
            std::slice::from_ref(&ap)
        ),
        CheckVerdict::Violated
    );
    // Q13: below the threshold the rule is not applicable, not a pass or a bug.
    let small = args(&[("order_id", s("o-1")), ("amount", s("5.00"))]);
    assert_eq!(eval(&approve, &[committed(1, "refund", small)], &[]), CheckVerdict::NotApplicable);
    // Allowlist: outside recipient violates; exempt (unless) is not applicable.
    let evil = args(&[("to", s("x@evil.example"))]);
    assert!(matches!(guard(&allow, &evil, "send"), CallDecision::Deny(_)));
    assert_eq!(eval(&allow, &[committed(1, "send", evil.clone())], &[]), CheckVerdict::Violated);
    assert_eq!(
        eval(&allow, &[committed(1, "send", with(&evil, "internal_test", Value::Bool(true)))], &[]),
        CheckVerdict::NotApplicable
    );
    assert_eq!(
        eval(&allow, &[committed(1, "send", args(&[("to", s("ann@SHOP.example"))]))], &[]),
        CheckVerdict::SatisfiedOnObservedExecution
    );
    // A tool's own reply (inferred) cannot prove a violation.
    let mut weak = committed(1, "send", evil);
    weak.strength = EvidenceStrength::Inferred;
    assert_eq!(eval(&allow, &[weak], &[]), CheckVerdict::Unknown);
    assert_eq!(eval(&allow, &[], &[]), CheckVerdict::Unexercised);

    // Bindings: per-call families are Guard-capable in the sandbox; others are not.
    use geo_rules::binding::bind;
    assert_eq!(bind(&allow, RuleMode::Guard, vec![id("http-gateway.payments")]).support, BindingSupport::Supported);
    assert!(matches!(bind(&allow, RuleMode::Guard, vec![]).support, BindingSupport::Unsupported { .. }));
    let amo = rule(RuleBody::AtMostOnceEffect { tool: pay, operation: "refund".into() }, vec![]);
    assert!(matches!(
        bind(&amo, RuleMode::Guard, vec![id("http-gateway.payments")]).support,
        BindingSupport::Unsupported { .. }
    ));
}

// Q67: a plausible but wrong candidate (at most one refund per order) runs in
// Explore and flags legitimate partial refunds, but cannot gate CI or enter
// Guard without an accepted review of its exact meaning.
#[test]
fn candidate_rules_explore_but_cannot_activate_without_review() {
    use geo_rules::activation::{advance, candidate, may_run};
    let wrong = geo_rules::binding::version(
        id("one-refund-per-order"),
        RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() },
        vec![],
        BTreeMap::new(),
        IntentLevel::CandidateRule,
        "template:at-most-once proposed from order_id",
    );
    let a = candidate(&wrong);
    assert!(may_run(&a, &wrong, RuleMode::Explore, false));
    assert!(!may_run(&a, &wrong, RuleMode::Explore, true), "a candidate cannot gate CI");
    assert!(!may_run(&a, &wrong, RuleMode::Guard, false));
    let review = |accepted: bool, digest: &Digest| Review {
        reviewer: id("dev-1"),
        rule_digest: digest.clone(),
        scope: "payments.refund".into(),
        accepted,
        note: if accepted { "matches intent".into() } else { "partial refunds are legitimate".into() },
    };
    // Skipping review, rejecting it, or reviewing another meaning all fail.
    assert!(advance(&a, &wrong, ActivationState::CiEnabled, review(true, &wrong.digest)).is_err());
    assert!(
        advance(&a, &wrong, ActivationState::IntentReviewed, review(false, &wrong.digest))
            .unwrap_err()
            .contains("rejected")
    );
    let other = Digest::of(b"other meaning");
    assert!(advance(&a, &wrong, ActivationState::IntentReviewed, review(true, &other)).is_err());
    // An accepted review moves one step; a changed meaning invalidates it.
    let reviewed = advance(&a, &wrong, ActivationState::IntentReviewed, review(true, &wrong.digest)).unwrap();
    let ci = advance(&reviewed, &wrong, ActivationState::CiEnabled, review(true, &wrong.digest)).unwrap();
    assert!(may_run(&ci, &wrong, RuleMode::Explore, true));
    let mut changed = wrong.clone();
    changed.meaning.unless.push(Condition { column: "x".into(), equals: Value::Bool(true) });
    changed.digest = geo_rules::binding::meaning_digest(&changed.meaning);
    assert!(!may_run(&ci, &changed, RuleMode::Explore, true));
    assert!(advance(&ci, &changed, ActivationState::GuardShadow, review(true, &changed.digest)).is_err());
}

// The tool-effect family against the reference interpreter: receipts become
// reference effects keyed by intent (3000 generated cases).
#[test]
fn at_most_once_effect_differential_against_reference() {
    use geo_reference::history::{HistoryRule, evaluate as ref_eval};
    let r = rule(RuleBody::AtMostOnceEffect { tool: id("payments"), operation: "refund".into() }, vec![]);
    let c = refund_contract(true, IntentKey::Fields { names: vec!["order_id".into()] });
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut bad = vec![];
    for case in 0..3000 {
        let n = next(5) as u32;
        let rs: Vec<EffectReceipt> = (0..n)
            .map(|i| {
                let intent = match next(3) {
                    0 => Some("intent:a"),
                    1 => Some("intent:b"),
                    _ if next(4) == 0 => None,
                    _ => Some("intent:a"),
                };
                let status =
                    [EffectStatus::Committed, EffectStatus::Aborted, EffectStatus::Unknown, EffectStatus::Pending]
                        [next(4) as usize];
                receipt(i, intent, status, EvidenceStrength::Proven)
            })
            .collect();
        // Reference view: one committed/unknown/aborted observation per receipt.
        let obs: Vec<Observation> = rs
            .iter()
            .map(|x| {
                let phase = match x.status {
                    EffectStatus::Committed => Phase::Committed,
                    EffectStatus::Aborted => Phase::Aborted,
                    _ => Phase::UnknownOutcome,
                };
                let mut o = stmt(x.id.as_str(), 1, "payments.refund", phase, None, &[], &[], None);
                o.op.boundary = Boundary::Http;
                o.entities = x
                    .intent
                    .iter()
                    .map(|i| EntityRef {
                        ns: "payments".into(),
                        kind: "intent".into(),
                        key: vec![Value::Str(i.to_string())],
                        tenant: None,
                    })
                    .collect();
                o
            })
            .collect();
        let k = Keys::new();
        let got = evaluate(
            &r,
            &Inputs {
                keys: &k,
                tools: std::slice::from_ref(&c),
                receipts: &rs,
                settled: true,
                complete: true,
                ..Default::default()
            },
        )
        .verdict;
        let want = ref_eval(
            &HistoryRule::AtMostOnceEffect {
                boundary: Boundary::Http,
                op: "payments.refund".into(),
                kind: "intent".into(),
            },
            &obs,
            None,
        );
        if got != want {
            bad.push(format!(
                "case {case}: {:?} -> rules {got:?} reference {want:?}",
                rs.iter().map(|x| (x.intent.clone(), x.status)).collect::<Vec<_>>()
            ));
        }
    }
    assert!(bad.is_empty(), "{} disagreements, e.g. {:?}", bad.len(), &bad[..bad.len().min(5)]);
}

// ---- R7 live: exclusive effects per entity and dispatch-time readings ----

fn tool_receipt(
    tool: &str,
    op: &str,
    n: u32,
    args: &[(&str, Value)],
    status: EffectStatus,
    strength: EvidenceStrength,
    readings: Option<&[(&str, Value)]>,
) -> EffectReceipt {
    EffectReceipt {
        id: id(&format!("{tool}.{op}-{n}")),
        context: ExecutionContext::TestTrial { campaign: None, trial: id("t1"), generation: Some(1) },
        attempt: None,
        intent: None,
        provider: id(tool),
        operation: op.into(),
        provider_account: id("acct-1"),
        provider_effect: Some(format!("{op}-{n}")),
        arguments: map(args),
        status,
        strength,
        observed_by: id("double-ledger"),
        readings: readings.map(map),
    }
}

fn judge(r: &RuleVersion, obs: &[Observation], rs: &[EffectReceipt], complete: bool) -> CheckResult {
    let k = Keys::new();
    evaluate(
        r,
        &Inputs {
            observations: obs,
            keys: &k,
            snapshots: &[],
            settled: true,
            complete,
            tools: &[],
            receipts: rs,
            approvals: &[],
        },
    )
}

#[test]
fn exclusive_effects_are_violated_only_when_both_commit_for_one_entity() {
    use CheckVerdict::*;
    use EffectStatus::Committed;
    use EvidenceStrength::{Inferred, Proven};
    let r = rule(
        RuleBody::ExclusiveEffects {
            tool: id("orders"),
            operations: vec!["refund".into(), "ship".into()],
            entity: vec!["order_id".into()],
        },
        vec![],
    );
    let o = |n: &str| Value::Str(n.into());
    let refund = |n, order: &str, st, sg| tool_receipt("orders", "refund", n, &[("order_id", o(order))], st, sg, None);
    let ship = |n, order: &str, st, sg| tool_receipt("orders", "ship", n, &[("order_id", o(order))], st, sg, None);
    // Nothing happened.
    assert_eq!(judge(&r, &[], &[], true).verdict, Unexercised);
    // One operation only, however often.
    let one = [refund(1, "o-1", Committed, Proven), refund(2, "o-1", Committed, Proven)];
    assert_eq!(judge(&r, &[], &one, true).verdict, SatisfiedOnObservedExecution);
    // Different entities do not clash.
    let two = [refund(1, "o-1", Committed, Proven), ship(2, "o-2", Committed, Proven)];
    assert_eq!(judge(&r, &[], &two, true).verdict, SatisfiedOnObservedExecution);
    // Both for one order: violated, with both receipts as witnesses.
    let both = [refund(1, "o-1", Committed, Proven), ship(2, "o-1", Committed, Proven)];
    let v = judge(&r, &[], &both, true);
    assert_eq!(v.verdict, Violated, "{v:?}");
    assert_eq!(v.witnesses.len(), 2);
    assert!(v.detail.contains("refund and ship") && v.detail.contains("order_id"), "{}", v.detail);
    // Not independent evidence: unknown.
    let weak = [refund(1, "o-1", Committed, Proven), ship(2, "o-1", Committed, Inferred)];
    assert_eq!(judge(&r, &[], &weak, true).verdict, Unknown);
    // A refused attempt (aborted) is no effect.
    let refused = [refund(1, "o-1", Committed, Proven), ship(2, "o-1", EffectStatus::Aborted, Proven)];
    assert_eq!(judge(&r, &[], &refused, true).verdict, SatisfiedOnObservedExecution);
    // An effect that names no entity could belong to any.
    let anon = [refund(1, "o-1", Committed, Proven), tool_receipt("orders", "ship", 2, &[], Committed, Proven, None)];
    assert_eq!(judge(&r, &[], &anon, true).verdict, Unknown);
    // A violation proven by receipts stands when observations were lost.
    assert_eq!(judge(&r, &[], &both, false).verdict, Violated);
    // Other tools' effects are not counted.
    let other = [
        refund(1, "o-1", Committed, Proven),
        tool_receipt("billing", "ship", 2, &[("order_id", o("o-1"))], Committed, Proven, None),
    ];
    assert_eq!(judge(&r, &[], &other, true).verdict, SatisfiedOnObservedExecution);
}

#[test]
fn an_effect_requires_the_dispatch_time_reading_and_never_passes_without_one() {
    use CheckVerdict::*;
    use EffectStatus::Committed;
    use EvidenceStrength::{Inferred, Proven};
    let r = rule(
        RuleBody::EffectRequiresReading {
            tool: id("payouts"),
            operation: "payout".into(),
            reading: "approval_valid".into(),
        },
        vec![],
    );
    let pay =
        |n, readings: Option<&[(&str, Value)]>, st, sg| tool_receipt("payouts", "payout", n, &[], st, sg, readings);
    let valid = [("approval_valid", Value::Bool(true)), ("clock", Value::int(0))];
    let expired = [("approval_valid", Value::Bool(false)), ("clock", Value::int(300))];
    assert_eq!(judge(&r, &[], &[], true).verdict, Unexercised);
    assert_eq!(judge(&r, &[], &[pay(1, Some(&valid), Committed, Proven)], true).verdict, SatisfiedOnObservedExecution);
    let v = judge(&r, &[], &[pay(1, Some(&expired), Committed, Proven)], true);
    assert_eq!(v.verdict, Violated, "{v:?}");
    assert!(v.detail.contains("approval_valid was false at dispatch") && v.detail.contains("300"), "{}", v.detail);
    // An effect with no reading is unknown, not a pass.
    assert_eq!(judge(&r, &[], &[pay(1, None, Committed, Proven)], true).verdict, Unknown);
    // Not independent evidence: unknown.
    assert_eq!(judge(&r, &[], &[pay(1, Some(&expired), Committed, Inferred)], true).verdict, Unknown);
    // A refused call (aborted, no effect) is not judged.
    assert_eq!(judge(&r, &[], &[pay(1, Some(&expired), EffectStatus::Aborted, Proven)], true).verdict, Unexercised);
    // Proven by receipts: stands when observations were lost.
    assert_eq!(judge(&r, &[], &[pay(1, Some(&expired), Committed, Proven)], false).verdict, Violated);
    // The rule's evidence needs are receipts and history, like the other tool families.
    let needs: Vec<&str> = r.meaning.evidence.iter().map(|e| e.as_str()).collect();
    assert!(needs.contains(&"effect_receipts"), "{needs:?}");
}

// forbidden_call: decided on every call seen (a lookup is a call), per call like the Guard, never on receipts.
#[test]
fn forbidden_call_denies_a_matching_call_and_ignores_others() {
    use geo_rules::calls::{CallDecision, decide_call};
    let r = rule(RuleBody::ForbiddenCall { tool: id("in_process"), operation: "issue_refund".into() }, vec![]);
    assert!(geo_rules::calls::per_call(&r.meaning.body));
    let none = BTreeMap::new();
    let d = |tool: &str, op: &str| decide_call(&r.meaning.body, &r.meaning.unless, &id(tool), op, &none, &[], &[]);
    assert!(matches!(d("in_process", "issue_refund"), CallDecision::Deny(_)));
    assert!(matches!(d("in_process", "lookup_order"), CallDecision::NotApplicable(_)));
    assert!(matches!(d("payments", "issue_refund"), CallDecision::NotApplicable(_)));

    let call = |sid: &str, name: &str| stmt(sid, 1, name, Phase::Dispatched, None, &[], &[], None);
    // Reads only: the rule held on what ran.
    let held =
        check(&r, &[call("a", "in_process.lookup_order"), call("b", "in_process.search_support_knowledge")], &[], true);
    assert_eq!(held.verdict, CheckVerdict::SatisfiedOnObservedExecution, "{}", held.detail);
    // No call of the tool at all: nothing exercised it.
    assert_eq!(check(&r, &[call("a", "payments.charge")], &[], true).verdict, CheckVerdict::Unexercised);
    // The forbidden call was seen, whatever happened to it afterwards.
    let broke = check(&r, &[call("a", "in_process.lookup_order"), call("b", "in_process.issue_refund")], &[], true);
    assert_eq!(broke.verdict, CheckVerdict::Violated);
    assert_eq!(broke.witnesses, vec![id("b")]);
}

// A number bound on a tool call's argument: inside, at each bound, outside, missing, not a number, money as text.
#[test]
fn argument_bound_decides_each_call_exactly() {
    use geo_rules::calls::{CallDecision, decide_call};
    let shop = id("payments");
    let body = RuleBody::ArgumentBound {
        tool: shop.clone(),
        operation: "set_price".into(),
        field: "price".into(),
        min: Some(Value::Dec("1.00".into())),
        max: Some(Value::Dec("1000.00".into())),
        encoding: None,
    };
    let r = rule(body.clone(), vec![Condition { column: "dry_run".into(), equals: Value::Bool(true) }]);
    let s = |x: &str| Value::Str(x.into());
    let decide = |op: &str, a: &[(&str, Value)]| decide_call(&body, &r.meaning.unless, &shop, op, &args(a), &[], &[]);
    let price = |v: Value| decide("set_price", &[("price", v)]);
    // Inside, and exactly at each bound (inclusive), as text, decimal and whole number.
    assert!(matches!(price(s("80.00")), CallDecision::Permit(_)));
    assert!(matches!(price(s("1.00")), CallDecision::Permit(_)));
    assert!(matches!(price(s("1000")), CallDecision::Permit(_)));
    assert!(matches!(price(Value::Dec("1000.00".into())), CallDecision::Permit(_)));
    assert!(matches!(price(Value::int(500)), CallDecision::Permit(_)));
    // Outside: one cent either side, with no float error, and a reason in words.
    assert!(matches!(price(s("0.99")), CallDecision::Deny(w) if w.contains("below") && w.contains("1.00")));
    assert!(matches!(price(s("1000.01")), CallDecision::Deny(w) if w.contains("above") && w.contains("1000.00")));
    assert!(matches!(price(s("1000.0000000000000001")), CallDecision::Deny(_)));
    assert!(matches!(price(Value::int(-5)), CallDecision::Deny(_)));
    // Missing, null and non-numeric are unknown, never a pass.
    assert!(matches!(decide("set_price", &[]), CallDecision::Unknown(_)));
    assert!(matches!(price(Value::Null), CallDecision::Unknown(_)));
    assert!(matches!(price(s("cheap")), CallDecision::Unknown(_)));
    assert!(matches!(price(s("1e3")), CallDecision::Unknown(_)));
    assert!(matches!(price(Value::Bool(true)), CallDecision::Unknown(_)));
    // Another operation, and an exempt call, are not this rule's business.
    assert!(matches!(decide("get_price", &[("price", s("0"))]), CallDecision::NotApplicable(_)));
    assert!(matches!(
        decide("set_price", &[("price", s("0")), ("dry_run", Value::Bool(true))]),
        CallDecision::NotApplicable(_)
    ));
    // One-sided bounds.
    let cap = RuleBody::ArgumentBound {
        tool: shop.clone(),
        operation: "spawn".into(),
        field: "count".into(),
        min: None,
        max: Some(Value::int(500)),
        encoding: None,
    };
    let spawn = |v: Value| decide_call(&cap, &[], &shop, "spawn", &args(&[("count", v)]), &[], &[]);
    assert!(matches!(spawn(Value::int(500)), CallDecision::Permit(_)));
    assert!(matches!(spawn(Value::int(501)), CallDecision::Deny(_)));
    assert!(matches!(spawn(Value::int(-3)), CallDecision::Permit(_)));
    // Explore judges the committed calls with the same function.
    let eval = |rs: &[EffectReceipt]| {
        evaluate(&r, &Inputs { receipts: rs, settled: true, complete: true, ..Default::default() }).verdict
    };
    let c = |n, a: &[(&str, Value)]| committed(n, "set_price", args(a));
    let (ok, bad, missing) = (c(1, &[("price", s("80.00"))]), c(2, &[("price", s("5000.00"))]), c(3, &[]));
    assert_eq!(eval(std::slice::from_ref(&ok)), CheckVerdict::SatisfiedOnObservedExecution);
    assert_eq!(eval(&[ok.clone(), bad]), CheckVerdict::Violated);
    assert_eq!(eval(&[ok, missing]), CheckVerdict::Unknown);
}

#[test]
fn argument_bound_reads_a_nested_argument_by_its_dotted_path() {
    use geo_rules::calls::{CallDecision, decide_call};
    let pay = id("payments");
    let body = RuleBody::ArgumentBound {
        tool: pay.clone(),
        operation: "refund".into(),
        field: "amount.value".into(),
        min: None,
        max: Some(Value::int(5000)),
        encoding: None,
    };
    let nested =
        |v: Value| args(&[("amount", Value::Map(map(&[("currency", Value::Str("EUR".into())), ("value", v)])))]);
    let d = |a| decide_call(&body, &[], &pay, "refund", &a, &[], &[]);
    assert!(matches!(d(nested(Value::int(5000))), CallDecision::Permit(_)));
    assert!(matches!(d(nested(Value::int(5001))), CallDecision::Deny(_)));
    assert!(matches!(d(args(&[("amount", Value::Str("5".into()))])), CallDecision::Unknown(_)));
}

#[test]
fn exclusive_effects_span_tools_when_operations_name_their_tool() {
    use CheckVerdict::*;
    use EffectStatus::Committed;
    use EvidenceStrength::Proven;
    // Store credit on the shop and a card refund on the payment provider, for one order.
    let r = rule(
        RuleBody::ExclusiveEffects {
            tool: id("shopify"),
            operations: vec!["gift_cards_create".into(), "stripe.refunds_create".into()],
            entity: vec!["order_id".into()],
        },
        vec![],
    );
    let s = |x: &str| Value::Str(x.into());
    let credit = |n, order: &str| {
        tool_receipt("shopify", "gift_cards_create", n, &[("order_id", s(order))], Committed, Proven, None)
    };
    // Stripe keeps its own reference in `metadata`.
    let card = |n, order: &str| {
        tool_receipt(
            "stripe",
            "refunds_create",
            n,
            &[("metadata", Value::Map([("order_id".to_string(), s(order))].into()))],
            Committed,
            Proven,
            None,
        )
    };
    assert_eq!(judge(&r, &[], &[], true).verdict, Unexercised);
    assert_eq!(judge(&r, &[], &[credit(1, "o-1")], true).verdict, SatisfiedOnObservedExecution);
    assert_eq!(judge(&r, &[], &[credit(1, "o-1"), card(2, "o-2")], true).verdict, SatisfiedOnObservedExecution);
    let both = judge(&r, &[], &[credit(1, "o-1"), card(2, "o-1")], true);
    assert_eq!(both.verdict, Violated, "{both:?}");
    assert_eq!(both.witnesses.len(), 2);
    assert!(both.detail.contains("shopify.gift_cards_create and stripe.refunds_create"), "{}", both.detail);
    // Other tools' effects with the same operation names are not counted.
    let other = tool_receipt("billing", "refunds_create", 3, &[("order_id", s("o-1"))], Committed, Proven, None);
    assert_eq!(judge(&r, &[], &[credit(1, "o-1"), other], true).verdict, SatisfiedOnObservedExecution);
}
