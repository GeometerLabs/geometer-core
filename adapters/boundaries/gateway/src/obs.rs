//! Tracker events -> contract Observations. The gateway reports what the
//! wire shows (statement, parameters, transaction outcome, predicate
//! footprint); the host enriches entities from introspected keys.

use crate::sql::Operand;
use crate::track::{Ev, Outcome, Stmt};
use geo_contracts::*;
use std::collections::BTreeMap;

pub struct Ctx<'a> {
    pub service: &'a str,
    pub context: &'a ExecutionContext,
    pub conn: u64,
}

fn id(s: String) -> Id {
    Id::new(s).expect("gateway ids are well-formed")
}

fn phase(o: Outcome) -> Phase {
    match o {
        Outcome::Completed => Phase::Completed,
        Outcome::Committed => Phase::Committed,
        Outcome::Aborted | Outcome::Failed => Phase::Aborted,
        Outcome::Unknown => Phase::UnknownOutcome,
    }
}

impl Ctx<'_> {
    fn stmt_id(&self, n: u64) -> Id {
        id(format!("{}-c{}-s{}", self.service, self.conn, n))
    }
    fn txn_id(&self, n: u64) -> Id {
        id(format!("{}-c{}-t{}", self.service, self.conn, n))
    }
    fn actor(&self) -> Id {
        id(format!("{}-c{}", self.service, self.conn))
    }
    fn source(&self) -> Id {
        id(format!("pg-gateway.{}", self.service))
    }

    fn base(&self, oid: Id, phase: Phase, name: String, txn: Option<u64>) -> Observation {
        Observation {
            id: oid,
            context: self.context.clone(),
            seq: 0, // assigned by the control writer
            phase,
            source: self.source(),
            actor: Some(self.actor()),
            principal: None,
            action: None,
            intent: None,
            attempt: None,
            op: OperationRef { boundary: Boundary::Sql, name },
            footprints: vec![],
            entities: vec![],
            values: BTreeMap::new(),
            txn: txn.map(|t| self.txn_id(t)),
            causes: vec![],
            observer: false,
        }
    }

    fn stmt(&self, s: &Stmt) -> Observation {
        let name = match &s.info.table {
            Some(t) => format!("{}:{t}", s.info.verb),
            None => s.info.verb.clone(),
        };
        let mut o = self.base(self.stmt_id(s.id), phase(s.outcome), name, s.txn);
        o.action = s.action.as_ref().and_then(|a| Id::new(a.clone()).ok());
        if s.id > 1 {
            // Within one connection, statements are in program order.
            o.causes.push(CausalEdge {
                from: self.stmt_id(s.id - 1),
                kind: CausalKind::ProgramOrder,
                strength: EvidenceStrength::Proven,
            });
        }
        let resolve = |op: &Operand| match op {
            Operand::Param(n) => s.params.get(n.wrapping_sub(1)).cloned().unwrap_or(Value::Absent),
            Operand::Lit(v) => v.clone(),
        };
        let mut wh = BTreeMap::new();
        for (c, op) in &s.info.eq {
            wh.insert(c.clone(), resolve(op));
        }
        if let Some(t) = &s.info.table {
            let access = match s.info.verb.as_str() {
                "select" => Access::Read,
                "update" | "delete" => Access::ReadWrite,
                _ => Access::Write,
            };
            let scope = if s.info.complex || s.info.verb == "insert" {
                FootprintScope::Unknown
            } else if wh.is_empty() {
                FootprintScope::Predicate { expr: "true".into() }
            } else {
                let expr = wh
                    .iter()
                    .map(|(k, v)| format!("{k}={}", String::from_utf8_lossy(&Canon::encode(v))))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                FootprintScope::Predicate { expr }
            };
            o.footprints.push(Footprint { ns: format!("{}.{t}", self.service), access, scope });
        }
        o.values.insert("sql".into(), Value::str(&s.sql));
        o.values.insert("params".into(), Value::List(s.params.clone()));
        let mut set = BTreeMap::new();
        for (c, op) in &s.info.assign {
            // Absent marks a computed value whose result the wire does not show.
            set.insert(c.clone(), op.as_ref().map(resolve).unwrap_or(Value::Absent));
        }
        if !wh.is_empty() {
            o.values.insert("where".into(), Value::Map(wh));
        }
        if !set.is_empty() {
            o.values.insert("set".into(), Value::Map(set));
        }
        if let Some(r) = s.rows {
            o.values.insert("rows_affected".into(), Value::int(r as i128));
        }
        if let Some(t) = &s.tag {
            o.values.insert("command_tag".into(), Value::str(t));
        }
        if let Some((code, msg)) = &s.error {
            o.values.insert("error_code".into(), Value::str(code));
            o.values.insert("error".into(), Value::str(msg));
        }
        o
    }

    pub fn convert(&self, ev: &Ev) -> Observation {
        match ev {
            Ev::Stmt(s) => self.stmt(s),
            Ev::TxnEnd { txn, outcome, statements } => {
                // An unknown outcome only arises from a COMMIT whose reply was lost.
                let name = if matches!(outcome, Outcome::Committed | Outcome::Unknown) { "commit" } else { "rollback" };
                let mut o = self.base(
                    id(format!("{}-c{}-t{}-end", self.service, self.conn, txn)),
                    phase(*outcome),
                    name.into(),
                    Some(*txn),
                );
                o.values.insert(
                    "statements".into(),
                    Value::List(statements.iter().map(|n| Value::str(self.stmt_id(*n).to_string())).collect()),
                );
                o
            }
            Ev::SavepointRollback { txn, statements } => {
                let first = statements.first().copied().unwrap_or(0);
                let mut o = self.base(
                    id(format!("{}-c{}-t{}-sp{first}", self.service, self.conn, txn)),
                    Phase::Aborted,
                    "rollback_to_savepoint".into(),
                    Some(*txn),
                );
                o.values.insert(
                    "statements".into(),
                    Value::List(statements.iter().map(|n| Value::str(self.stmt_id(*n).to_string())).collect()),
                );
                o
            }
        }
    }
}

/// An injected fault, as observer evidence.
pub fn fault(service: &str, context: &ExecutionContext, conn: u64, name: &str) -> Observation {
    let mut values = BTreeMap::new();
    values.insert("connection".into(), Value::int(conn as i128));
    Observation {
        id: id(format!("{service}-c{conn}-{name}")),
        context: context.clone(),
        seq: 0,
        phase: Phase::Completed,
        source: id(format!("pg-gateway.{service}")),
        actor: None,
        principal: None,
        action: None,
        intent: None,
        attempt: None,
        op: OperationRef { boundary: Boundary::Custom, name: format!("fault.{name}") },
        footprints: vec![],
        entities: vec![],
        values,
        txn: None,
        causes: vec![],
        observer: true,
    }
}
