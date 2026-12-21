//! Deterministic rule proposals (plan R8a, architecture §9.2): candidate
//! rules from declared store constraints, API schemas, tool-contract
//! templates and existing test assertions, compiled to the same typed rules
//! as declared ones.
//!
//! Every source produces [`Proposal`]s with their provenance. [`compile`]
//! canonicalizes each one, validates it against the project's [`Catalog`]
//! (unknown table/column/operation, type mismatch, impossible observation
//! are rejected and counted), merges proposals with the same meaning digest
//! into one candidate that keeps every source, binds it per mode and checks
//! it against the declared seed state. Every candidate's intent is
//! `candidate_rule`; only an accepted review (see [`crate::activation`])
//! moves it further. Nothing here decides that a candidate is true intent.

pub mod assertions;
pub mod model;
pub mod openapi;
pub mod sql;
pub mod templates;

use crate::binding;
use crate::{StateCheck, canonical_number, check_state};
use geo_contracts::*;
use std::collections::{BTreeMap, BTreeSet};

pub type Row = BTreeMap<String, Value>;

/// Column types the pipeline distinguishes.
#[derive(Debug, Clone, PartialEq)]
pub enum ColType {
    Integer,
    Decimal,
    Float,
    Text,
    Bool,
    /// A declared enumerated type with its labels.
    Enum(String, Vec<String>),
    Other(String),
}

impl ColType {
    pub fn numeric(&self) -> bool {
        matches!(self, ColType::Integer | ColType::Decimal | ColType::Float)
    }

    pub fn name(&self) -> String {
        match self {
            ColType::Integer => "integer".into(),
            ColType::Decimal => "decimal".into(),
            ColType::Float => "float".into(),
            ColType::Text => "text".into(),
            ColType::Bool => "boolean".into(),
            ColType::Enum(n, _) => format!("enum {n}"),
            ColType::Other(n) => n.clone(),
        }
    }

    /// Whether a literal can be a value of this type. Types the pipeline
    /// does not model accept nothing, so rules over them are rejected.
    pub fn accepts(&self, v: &Value) -> bool {
        match (self, v) {
            (_, Value::Null) => true,
            (ColType::Integer, Value::Int(_)) => true,
            (ColType::Decimal | ColType::Float, Value::Int(_) | Value::Dec(_)) => true,
            (ColType::Text, Value::Str(_)) => true,
            (ColType::Bool, Value::Bool(_)) => true,
            (ColType::Enum(_, labels), Value::Str(s)) => labels.contains(s),
            _ => false,
        }
    }

    /// Two columns whose values can be equal (keys, references, equalities).
    pub fn comparable(&self, other: &ColType) -> bool {
        (self.numeric() && other.numeric())
            || matches!(
                (self, other),
                (ColType::Text | ColType::Enum(..), ColType::Text | ColType::Enum(..)) | (ColType::Bool, ColType::Bool)
            )
            || (self == other && !matches!(self, ColType::Other(_)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub ty: ColType,
    pub nullable: bool,
    /// The column default as a value: a literal, `Absent` for a computed
    /// default (sequence, function), `Null` when none is declared.
    pub default: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: BTreeMap<String, Column>,
    /// Declared column order (for INSERT without a column list).
    pub order: Vec<String>,
    pub primary: Vec<String>,
}

/// One SQL service: its tables and what an environment can observe of it.
#[derive(Debug, Clone, Default)]
pub struct Store {
    /// Recipe id of the service ("postgres"), or empty when unknown.
    pub engine: String,
    /// An observer can read its rows (final and baseline state).
    pub state: bool,
    /// A protocol gateway sees its statements and transaction outcomes.
    pub history: bool,
    pub tables: BTreeMap<String, Table>,
}

/// What the project declares, to validate proposals against.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// Service id -> store.
    pub stores: BTreeMap<String, Store>,
    pub tools: Vec<ToolContract>,
}

type Reject = (RejectionClass, String);

impl Catalog {
    /// Resolve `<service>.<table>`.
    pub fn table(&self, ns: &str) -> Result<(&str, &Store, &Table), Reject> {
        let (svc, table) = ns
            .split_once('.')
            .ok_or_else(|| (RejectionClass::UnknownTable, format!("{ns} is not <service>.<table>")))?;
        let (svc, store) =
            self.stores.get_key_value(svc).ok_or_else(|| (RejectionClass::UnknownTable, format!("no store {svc}")))?;
        let t = store
            .tables
            .get(table)
            .ok_or_else(|| (RejectionClass::UnknownTable, format!("{svc} has no table {table}")))?;
        Ok((svc.as_str(), store, t))
    }

    fn column<'a>(&self, ns: &str, t: &'a Table, col: &str) -> Result<&'a Column, Reject> {
        t.columns.get(col).ok_or_else(|| (RejectionClass::UnknownColumn, format!("{ns} has no column {col}")))
    }

    /// Tables named `name` in any store, as (service, table).
    pub fn tables_named(&self, name: &str) -> Vec<(String, String)> {
        self.stores
            .iter()
            .filter(|(_, s)| s.tables.contains_key(name))
            .map(|(svc, _)| (svc.clone(), name.to_string()))
            .collect()
    }

    /// Columns named `name` in any table, as `<service>.<table>`.
    pub fn columns_named(&self, name: &str) -> Vec<String> {
        let mut out = vec![];
        for (svc, s) in &self.stores {
            for (t, table) in &s.tables {
                if table.columns.contains_key(name) {
                    out.push(format!("{svc}.{t}"));
                }
            }
        }
        out
    }

    fn contract(&self, tool: &Id, operation: &str) -> Result<&ToolContract, Reject> {
        self.tools
            .iter()
            .find(|c| &c.tool == tool && c.operation == operation)
            .ok_or_else(|| (RejectionClass::UnknownOperation, format!("no tool contract for {tool}.{operation}")))
    }
}

/// One raw proposal from a source, before validation and deduplication.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub body: RuleBody,
    pub unless: Vec<Condition>,
    pub units: BTreeMap<String, String>,
    pub source: RuleSource,
    /// A fixed rule id (templates keep their established ids).
    pub id: Option<String>,
    /// A fixed provenance text (templates keep their established text).
    pub provenance: Option<String>,
}

impl Proposal {
    pub fn new(body: RuleBody, unless: Vec<Condition>, source: RuleSource) -> Proposal {
        Proposal { body, unless, units: BTreeMap::new(), source, id: None, provenance: None }
    }
}

/// Declared seed rows of one table, and whether every row was read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seed {
    pub rows: Vec<Row>,
    pub complete: bool,
}

/// What source analyzers found.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub proposals: Vec<Proposal>,
    pub rejections: Vec<RuleRejection>,
    /// Things read but not interpreted (named, never silently ignored).
    pub notes: Vec<String>,
    /// Declared seed state per `<service>.<table>`.
    pub seed: BTreeMap<String, Seed>,
}

impl Found {
    pub fn extend(&mut self, other: Found) {
        self.proposals.extend(other.proposals);
        self.rejections.extend(other.rejections);
        self.notes.extend(other.notes);
        for (ns, s) in other.seed {
            let e = self.seed.entry(ns).or_insert_with(|| Seed { rows: vec![], complete: true });
            e.rows.extend(s.rows);
            e.complete &= s.complete;
        }
    }

    pub fn reject(
        &mut self,
        source: RuleSource,
        class: RejectionClass,
        subject: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.rejections.push(RuleRejection { source, class, subject: subject.into(), detail: detail.into() });
    }
}

/// The pipeline's result.
#[derive(Debug, Clone, Default)]
pub struct Proposals {
    pub candidates: Vec<RuleCandidate>,
    pub rejections: Vec<RuleRejection>,
    pub notes: Vec<String>,
}

impl Proposals {
    pub fn rejections_by_class(&self) -> BTreeMap<&'static str, usize> {
        let mut m = BTreeMap::new();
        for r in &self.rejections {
            *m.entry(r.class.as_str()).or_default() += 1;
        }
        m
    }
}

pub fn source(
    path: &str,
    line: Option<u32>,
    analyzer: &str,
    basis: RuleBasis,
    excerpt: impl Into<String>,
) -> RuleSource {
    RuleSource {
        span: SourceSpan { path: path.into(), line },
        analyzer: analyzer.into(),
        basis,
        excerpt: excerpt.into(),
        enforced_by: None,
    }
}

fn ns_of(body: &RuleBody) -> Option<&str> {
    match body {
        RuleBody::NumericBound { ns, .. }
        | RuleBody::EnumTransitions { ns, .. }
        | RuleBody::RowInvariant { ns, .. }
        | RuleBody::NotNull { ns, .. }
        | RuleBody::ValueDomain { ns, .. }
        | RuleBody::UniqueKey { ns, .. }
        | RuleBody::Reference { ns, .. } => Some(ns),
        _ => None,
    }
}

/// A short, human-readable statement of what a rule body says.
pub fn describe(body: &RuleBody) -> String {
    let v = |x: &Value| match canonical_number(x) {
        Value::Int(s) | Value::Dec(s) => s,
        Value::Str(s) => format!("{s:?}"),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        other => String::from_utf8_lossy(&other.encode()).into_owned(),
    };
    match body {
        RuleBody::NumericBound { ns, column, min, max } => match (min, max) {
            (Some(a), Some(b)) => format!("{ns}.{column} in [{}, {}]", v(a), v(b)),
            (Some(a), None) => format!("{ns}.{column} >= {}", v(a)),
            (None, Some(b)) => format!("{ns}.{column} <= {}", v(b)),
            (None, None) => format!("{ns}.{column} unbounded"),
        },
        RuleBody::ArgumentBound { tool, operation, field, min, max, .. } => match (min, max) {
            (Some(a), Some(b)) => format!("{tool}.{operation} {field} in [{}, {}]", v(a), v(b)),
            (Some(a), None) => format!("{tool}.{operation} {field} >= {}", v(a)),
            (None, Some(b)) => format!("{tool}.{operation} {field} <= {}", v(b)),
            (None, None) => format!("{tool}.{operation} {field} unbounded"),
        },
        RuleBody::NotNull { ns, column } => format!("{ns}.{column} is not null"),
        RuleBody::ValueDomain { ns, column, allowed } => {
            format!("{ns}.{column} in {{{}}}", allowed.iter().map(v).collect::<Vec<_>>().join(", "))
        }
        RuleBody::UniqueKey { ns, columns } => format!("{ns} unique ({})", columns.join(", ")),
        RuleBody::Reference { ns, columns, target_ns, target_columns } => {
            format!("{ns} ({}) references {target_ns} ({})", columns.join(", "), target_columns.join(", "))
        }
        RuleBody::RowInvariant { ns, left, right, .. } => format!("{ns}: {left} = {right}"),
        RuleBody::AtMostOnceEffect { tool, operation } => format!("at most one {tool}.{operation} effect per intent"),
        RuleBody::ExclusiveEffects { tool, operations, entity } => {
            format!("at most one of {} per {} ({})", operations.join(" / "), tool, entity.join(", "))
        }
        RuleBody::EffectRequiresReading { tool, operation, reading } => {
            format!("every {tool}.{operation} effect has {reading} at dispatch")
        }
        RuleBody::ForbiddenCall { tool, operation } => format!("{tool}.{operation} is never called"),
        RuleBody::AtMostOnce { op, identity } => format!("at most one committed {op} per ({})", identity.join(", ")),
        other => other.kind().to_string(),
    }
}

/// Canonical form, so equal meanings from different sources have equal
/// digests: numbers in one form, sorted and deduplicated sets, sorted key
/// columns (reference column pairs stay together), and a null exemption on
/// a bound's or domain's own column dropped (those families skip nulls).
pub fn canonical(body: &RuleBody, unless: &[Condition]) -> (RuleBody, Vec<Condition>) {
    let num = |v: &Option<Value>| v.as_ref().map(canonical_number);
    let enc = |v: &Value| v.encode();
    let body = match body {
        RuleBody::NumericBound { ns, column, min, max } => {
            RuleBody::NumericBound { ns: ns.clone(), column: column.clone(), min: num(min), max: num(max) }
        }
        RuleBody::ArgumentBound { tool, operation, field, min, max, encoding } => RuleBody::ArgumentBound {
            tool: tool.clone(),
            operation: operation.clone(),
            field: field.clone(),
            min: num(min),
            max: num(max),
            encoding: encoding.clone(),
        },
        RuleBody::ValueDomain { ns, column, allowed } => {
            let mut xs: Vec<Value> = allowed.iter().map(canonical_number).collect();
            xs.sort_by_key(enc);
            xs.dedup();
            RuleBody::ValueDomain { ns: ns.clone(), column: column.clone(), allowed: xs }
        }
        RuleBody::UniqueKey { ns, columns } => {
            let mut c = columns.clone();
            c.sort();
            c.dedup();
            RuleBody::UniqueKey { ns: ns.clone(), columns: c }
        }
        RuleBody::Reference { ns, columns, target_ns, target_columns } => {
            let mut pairs: Vec<(String, String)> =
                columns.iter().cloned().zip(target_columns.iter().cloned()).collect();
            pairs.sort();
            RuleBody::Reference {
                ns: ns.clone(),
                columns: pairs.iter().map(|p| p.0.clone()).collect(),
                target_ns: target_ns.clone(),
                target_columns: pairs.iter().map(|p| p.1.clone()).collect(),
            }
        }
        RuleBody::ExclusiveEffects { tool, operations, entity } => {
            let mut o = operations.clone();
            o.sort();
            o.dedup();
            RuleBody::ExclusiveEffects { tool: tool.clone(), operations: o, entity: entity.clone() }
        }
        other => other.clone(),
    };
    let own = match &body {
        RuleBody::NumericBound { column, .. } | RuleBody::ValueDomain { column, .. } => Some(column.as_str()),
        _ => None,
    };
    let mut u: Vec<Condition> = unless
        .iter()
        .map(|c| Condition { column: c.column.clone(), equals: canonical_number(&c.equals) })
        .filter(|c| !(Some(c.column.as_str()) == own && c.equals == Value::Null))
        .collect();
    u.sort_by(|a, b| (&a.column, a.equals.encode()).cmp(&(&b.column, b.equals.encode())));
    u.dedup();
    (body, u)
}

fn check_value(ns: &str, col: &str, c: &Column, v: &Value, what: &str) -> Result<(), Reject> {
    if c.ty.accepts(v) {
        Ok(())
    } else {
        Err((
            RejectionClass::TypeMismatch,
            format!("{what} {} does not fit {ns}.{col} ({})", String::from_utf8_lossy(&v.encode()), c.ty.name()),
        ))
    }
}

fn observable(svc: &str, s: &Store, history: bool) -> Result<(), Reject> {
    let engine = if s.engine.is_empty() { "unknown engine" } else { s.engine.as_str() };
    if !s.state {
        return Err((
            RejectionClass::ImpossibleObservation,
            format!("no observer reads the rows of {svc} ({engine}); its final state can never be read"),
        ));
    }
    if history && !s.history {
        return Err((
            RejectionClass::ImpossibleObservation,
            format!("no gateway observes statements of {svc} ({engine}); its effects can never be seen"),
        ));
    }
    Ok(())
}

/// A SQL statement operation `<verb>:<table>` whose table some store declares.
fn sql_op<'a>(cat: &'a Catalog, op: &str) -> Result<Vec<(&'a str, &'a Store, &'a Table)>, Reject> {
    let Some((verb, table)) = op.split_once(':') else {
        return Err((RejectionClass::UnknownOperation, format!("{op} is not <verb>:<table>")));
    };
    if !matches!(verb, "insert" | "update" | "delete") {
        return Err((RejectionClass::UnknownOperation, format!("{verb} is not a write statement")));
    }
    let hits: Vec<_> =
        cat.stores.iter().filter_map(|(svc, s)| s.tables.get(table).map(|t| (svc.as_str(), s, t))).collect();
    if hits.is_empty() {
        return Err((RejectionClass::UnknownTable, format!("no store has a table {table}")));
    }
    Ok(hits)
}

/// Validate a rule against the catalog. The first problem found is returned.
pub fn validate(body: &RuleBody, unless: &[Condition], cat: &Catalog) -> Result<(), (RejectionClass, String)> {
    // Conditions on the rule's own table (state families).
    let conds = |ns: &str, t: &Table, conds: &[Condition]| -> Result<(), Reject> {
        for c in conds {
            let col = cat.column(ns, t, &c.column)?;
            check_value(ns, &c.column, col, &c.equals, "condition value")?;
        }
        Ok(())
    };
    match body {
        RuleBody::NumericBound { ns, column, min, max } => {
            let (svc, s, t) = cat.table(ns)?;
            let c = cat.column(ns, t, column)?;
            if !c.ty.numeric() {
                return Err((RejectionClass::TypeMismatch, format!("{ns}.{column} is {}, not a number", c.ty.name())));
            }
            if min.is_none() && max.is_none() {
                return Err((RejectionClass::UnsupportedSemantics, "a bound without min or max".into()));
            }
            for b in min.iter().chain(max) {
                if !matches!(b, Value::Int(_) | Value::Dec(_)) {
                    return Err((RejectionClass::TypeMismatch, "a bound must be an exact number".into()));
                }
            }
            conds(ns, t, unless)?;
            observable(svc, s, false)
        }
        RuleBody::NotNull { ns, column } => {
            let (svc, s, t) = cat.table(ns)?;
            cat.column(ns, t, column)?;
            conds(ns, t, unless)?;
            observable(svc, s, false)
        }
        RuleBody::ValueDomain { ns, column, allowed } => {
            let (svc, s, t) = cat.table(ns)?;
            let c = cat.column(ns, t, column)?;
            if allowed.is_empty() {
                return Err((RejectionClass::UnsupportedSemantics, "an empty domain allows nothing".into()));
            }
            for v in allowed {
                if matches!(v, Value::Null) {
                    return Err((
                        RejectionClass::TypeMismatch,
                        "null is not a domain value (nulls are always allowed; use not_null)".into(),
                    ));
                }
                check_value(ns, column, c, v, "domain value")?;
            }
            conds(ns, t, unless)?;
            observable(svc, s, false)
        }
        RuleBody::UniqueKey { ns, columns } => {
            let (svc, s, t) = cat.table(ns)?;
            if columns.is_empty() {
                return Err((RejectionClass::UnsupportedSemantics, "a key without columns".into()));
            }
            for c in columns {
                cat.column(ns, t, c)?;
            }
            conds(ns, t, unless)?;
            observable(svc, s, false)
        }
        RuleBody::Reference { ns, columns, target_ns, target_columns } => {
            let (svc, s, t) = cat.table(ns)?;
            let (tsvc, ts, tt) = cat.table(target_ns)?;
            if columns.is_empty() || columns.len() != target_columns.len() {
                return Err((
                    RejectionClass::TypeMismatch,
                    "reference columns and target columns differ in number".into(),
                ));
            }
            for (c, tc) in columns.iter().zip(target_columns) {
                let a = cat.column(ns, t, c)?;
                let b = cat.column(target_ns, tt, tc)?;
                if !a.ty.comparable(&b.ty) {
                    return Err((
                        RejectionClass::TypeMismatch,
                        format!("{ns}.{c} ({}) cannot equal {target_ns}.{tc} ({})", a.ty.name(), b.ty.name()),
                    ));
                }
            }
            conds(ns, t, unless)?;
            observable(svc, s, false)?;
            observable(tsvc, ts, false)
        }
        RuleBody::RowInvariant { ns, when, left, right } => {
            let (svc, s, t) = cat.table(ns)?;
            let (a, b) = (cat.column(ns, t, left)?, cat.column(ns, t, right)?);
            if !a.ty.comparable(&b.ty) {
                return Err((
                    RejectionClass::TypeMismatch,
                    format!("{ns}.{left} ({}) cannot equal {ns}.{right} ({})", a.ty.name(), b.ty.name()),
                ));
            }
            conds(ns, t, when)?;
            conds(ns, t, unless)?;
            observable(svc, s, false)
        }
        RuleBody::EnumTransitions { ns, column, allowed } => {
            let (svc, s, t) = cat.table(ns)?;
            let c = cat.column(ns, t, column)?;
            for tr in allowed {
                check_value(ns, column, c, &tr.from, "transition value")?;
                check_value(ns, column, c, &tr.to, "transition value")?;
            }
            conds(ns, t, unless)?;
            observable(svc, s, true)
        }
        RuleBody::Conservation { terms } => {
            for term in terms {
                let (svc, s, t) = cat.table(&term.ns)?;
                let c = cat.column(&term.ns, t, &term.column)?;
                if c.ty != ColType::Integer {
                    return Err((
                        RejectionClass::TypeMismatch,
                        format!("{}.{} is not an integer", term.ns, term.column),
                    ));
                }
                cat.column(&term.ns, t, &term.group_by)?;
                observable(svc, s, true)?;
            }
            Ok(())
        }
        RuleBody::AtMostOnce { op, identity } => {
            for (svc, s, t) in sql_op(cat, op)? {
                for c in identity {
                    cat.column(&format!("{svc}.{}", op.split_once(':').unwrap().1), t, c)?;
                }
                observable(svc, s, true)?;
            }
            Ok(())
        }
        RuleBody::BoundedCompletion { trigger_op, completion_op, .. } => {
            for op in [trigger_op, completion_op] {
                for (svc, s, _) in sql_op(cat, op)? {
                    observable(svc, s, true)?;
                }
            }
            Ok(())
        }
        RuleBody::AtMostOnceEffect { tool, operation } => {
            let c = cat.contract(tool, operation)?;
            if c.effect_class == EffectClass::Read {
                return Err((
                    RejectionClass::TypeMismatch,
                    format!("{tool}.{operation} is a read: it has no effect to count"),
                ));
            }
            if let IntentKey::Unsupported { reason } = &c.intent_key {
                return Err((
                    RejectionClass::UnsupportedSemantics,
                    format!("{tool}.{operation} has no intent key: {reason}"),
                ));
            }
            Ok(())
        }
        RuleBody::ArgumentAllowlist { tool, operation, allowed_suffixes, .. } => {
            cat.contract(tool, operation)?;
            if allowed_suffixes.is_empty() {
                return Err((RejectionClass::UnsupportedSemantics, "an allowlist that allows nothing".into()));
            }
            Ok(())
        }
        RuleBody::ArgumentBound { tool, operation, min, max, .. } => {
            cat.contract(tool, operation)?;
            if min.is_none() && max.is_none() {
                return Err((RejectionClass::UnsupportedSemantics, "a bound without min or max".into()));
            }
            if !min.iter().chain(max).all(|b| matches!(b, Value::Int(_) | Value::Dec(_))) {
                return Err((RejectionClass::TypeMismatch, "a bound must be an exact number".into()));
            }
            if let (Some(a), Some(b)) = (min, max)
                && geo_contracts::value::compare_numeric(a, b) == Some(std::cmp::Ordering::Greater)
            {
                return Err((RejectionClass::UnsupportedSemantics, "the lowest value is above the highest".into()));
            }
            Ok(())
        }
        RuleBody::CallBoundApproval { tool, operation, threshold, .. } => {
            cat.contract(tool, operation)?;
            if !matches!(threshold, Value::Int(_) | Value::Dec(_)) {
                return Err((RejectionClass::TypeMismatch, "an approval threshold must be an exact number".into()));
            }
            Ok(())
        }
        RuleBody::ExclusiveEffects { tool, operations, entity } => {
            if operations.len() < 2 || entity.is_empty() {
                return Err((
                    RejectionClass::UnsupportedSemantics,
                    "exclusive effects need two operations and an entity key".into(),
                ));
            }
            for o in operations {
                let c = cat.contract(tool, o)?;
                if c.effect_class == EffectClass::Read {
                    return Err((RejectionClass::TypeMismatch, format!("{tool}.{o} is a read: it has no effect")));
                }
            }
            Ok(())
        }
        RuleBody::EffectRequiresReading { tool, operation, .. } => {
            let c = cat.contract(tool, operation)?;
            if c.effect_class == EffectClass::Read {
                return Err((RejectionClass::TypeMismatch, format!("{tool}.{operation} is a read: it has no effect")));
            }
            Ok(())
        }
        // Any operation can be forbidden, a read too; it only has to be one the tool has.
        RuleBody::ForbiddenCall { tool, operation } => cat.contract(tool, operation).map(|_| ()),
    }
}

fn slug(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "._:/@+-".contains(c) { c } else { '_' }).collect()
}

/// A stable id derived from the meaning: the family and its target, plus a
/// short digest of the exemptions when there are any.
pub fn candidate_id(body: &RuleBody, unless: &[Condition]) -> String {
    let base = match body {
        RuleBody::NumericBound { ns, column, min, max } => match (min, max) {
            (Some(_), None) => format!("{ns}.{column}.min"),
            (None, Some(_)) => format!("{ns}.{column}.max"),
            _ => format!("{ns}.{column}.range"),
        },
        RuleBody::NotNull { ns, column } => format!("{ns}.{column}.not-null"),
        RuleBody::ValueDomain { ns, column, .. } => format!("{ns}.{column}.domain"),
        RuleBody::UniqueKey { ns, columns } => format!("{ns}.unique.{}", columns.join("+")),
        RuleBody::Reference { ns, columns, target_ns, .. } => {
            format!(
                "{ns}.{}.references.{}",
                columns.join("+"),
                target_ns.split_once('.').map_or(target_ns.as_str(), |x| x.1)
            )
        }
        RuleBody::RowInvariant { ns, left, right, .. } => format!("{ns}.{left}.equals.{right}"),
        RuleBody::AtMostOnceEffect { tool, operation } => format!("{tool}.{operation}.at-most-once"),
        RuleBody::ExclusiveEffects { tool, operations, .. } => format!("{tool}.{}.exclusive", operations.join("+")),
        RuleBody::EffectRequiresReading { tool, operation, reading } => {
            format!("{tool}.{operation}.requires.{reading}")
        }
        RuleBody::ForbiddenCall { tool, operation } => format!("{tool}.{operation}.forbidden"),
        RuleBody::ArgumentBound { tool, operation, field, min, max, .. } => format!(
            "{tool}.{operation}.{field}.{}",
            match (min, max) {
                (Some(_), None) => "min",
                (None, Some(_)) => "max",
                _ => "range",
            }
        ),
        other => format!("{}.{}", other.kind(), &binding::meaning_digest(&meaning(other, unless)).hex()[..10]),
    };
    let mut id = format!("candidate.{}", slug(&base));
    if !unless.is_empty() {
        let d = Digest::of(
            &Value::List(unless.iter().map(|c| Value::Str(String::from_utf8_lossy(&c.encode()).into())).collect())
                .encode(),
        );
        id.push_str(&format!(".unless-{}", &d.hex()[..8]));
    }
    // Room for the finding id prefix (`f-<10 hex>-`) and a collision suffix
    // within the 200-character id limit.
    if id.len() > 150 {
        id = format!("candidate.{}", &binding::meaning_digest(&meaning(body, unless)).hex()[..24]);
    }
    id
}

fn meaning(body: &RuleBody, unless: &[Condition]) -> RuleMeaning {
    RuleMeaning {
        body: body.clone(),
        unless: unless.to_vec(),
        units: BTreeMap::new(),
        evidence: binding::required_evidence(body),
    }
}

/// Adapters that supply a rule's evidence in Explore: the store's observer
/// and gateway, or the tool's gateway and ledger.
pub fn explore_adapters(body: &RuleBody, cat: &Catalog) -> Vec<Id> {
    let mut out = BTreeSet::new();
    let mut store = |ns: &str| {
        if let Some((svc, _)) = ns.split_once('.')
            && let Some(s) = cat.stores.get(svc)
        {
            if s.state {
                out.insert(format!("observer.{svc}"));
            }
            if s.history {
                out.insert(format!("sql-gateway.{svc}"));
            }
        }
    };
    match body {
        RuleBody::Reference { ns, target_ns, .. } => {
            store(ns);
            store(target_ns);
        }
        RuleBody::Conservation { terms } => terms.iter().for_each(|t| store(&t.ns)),
        RuleBody::AtMostOnceEffect { tool, .. }
        | RuleBody::ArgumentAllowlist { tool, .. }
        | RuleBody::ArgumentBound { tool, .. }
        | RuleBody::CallBoundApproval { tool, .. }
        | RuleBody::ExclusiveEffects { tool, .. }
        | RuleBody::ForbiddenCall { tool, .. }
        | RuleBody::EffectRequiresReading { tool, .. } => {
            out.insert(format!("tool-gateway.{tool}"));
            out.insert(format!("tool-ledger.{tool}"));
        }
        b => {
            if let Some(ns) = ns_of(b) {
                store(ns);
            }
        }
    }
    out.into_iter().filter_map(|a| Id::new(a).ok()).collect()
}

/// Bindings of a rule in each mode.
pub fn bindings(r: &RuleVersion, cat: &Catalog) -> Vec<RuleBinding> {
    let explore = explore_adapters(&r.meaning.body, cat);
    let guard = if crate::calls::per_call(&r.meaning.body) { explore.clone() } else { vec![] };
    vec![
        binding::bind(r, RuleMode::Explore, explore),
        binding::bind(r, RuleMode::Guard, guard),
        binding::bind(r, RuleMode::Prove, vec![]),
    ]
}

fn basis_rank(b: RuleBasis) -> u8 {
    match b {
        RuleBasis::DeclaredConstraint => 0,
        RuleBasis::ContractTemplate => 1,
        RuleBasis::TestAssertion => 2,
        RuleBasis::ObservedRegularity => 3,
        RuleBasis::ModelProposal => 4,
    }
}

fn provenance_text(sources: &[RuleSource]) -> String {
    let at = |s: &RuleSource| match s.span.line {
        Some(l) => format!("{}:{l} ({})", s.span.path, s.analyzer),
        None => format!("{} ({})", s.span.path, s.analyzer),
    };
    let mut parts: Vec<String> = sources.iter().take(3).map(at).collect();
    if sources.len() > 3 {
        parts.push(format!("+{} more", sources.len() - 3));
    }
    parts.join("; ")
}

/// Check a state rule against the declared seed state. Only tables whose
/// seed rows were all read count; anything else is not reported.
pub fn baseline(r: &RuleVersion, seed: &BTreeMap<String, Seed>) -> Option<CheckResult> {
    // Nothing seeded in the rule's own table: nothing to report.
    if seed.get(ns_of(&r.meaning.body)?).is_none_or(|s| s.rows.is_empty()) {
        return None;
    }
    let state = |ns: &str| seed.get(ns).filter(|s| s.complete).map(|s| s.rows.as_slice());
    match check_state(r, &state)? {
        StateCheck::NotRead(_) => None,
        StateCheck::Decided(CheckVerdict::Unexercised, _) => None,
        StateCheck::Decided(verdict, detail) => Some(CheckResult {
            rule: r.id.clone(),
            verdict,
            intent: r.intent,
            witnesses: vec![],
            detail: if detail.is_empty() {
                "declared seed state".into()
            } else {
                format!("declared seed state: {detail}")
            },
        }),
    }
}

/// Validate, deduplicate and bind everything the sources found.
///
/// Candidates appear in the order their meaning was first proposed, so
/// feeding sources in a fixed order gives a fixed candidate order.
pub fn compile(found: Found, cat: &Catalog) -> Proposals {
    let mut out = Proposals { rejections: found.rejections, notes: found.notes, ..Default::default() };
    struct Group {
        body: RuleBody,
        unless: Vec<Condition>,
        units: BTreeMap<String, String>,
        sources: Vec<RuleSource>,
        id: Option<String>,
        provenance: Option<String>,
    }
    let mut order: Vec<Digest> = vec![];
    let mut groups: BTreeMap<Digest, Group> = BTreeMap::new();
    for p in found.proposals {
        let (body, unless) = canonical(&p.body, &p.unless);
        if let Err((class, detail)) = validate(&body, &unless, cat) {
            out.rejections.push(RuleRejection { source: p.source, class, subject: describe(&body), detail });
            continue;
        }
        let m = RuleMeaning {
            body: body.clone(),
            unless: unless.clone(),
            units: p.units.clone(),
            evidence: binding::required_evidence(&body),
        };
        let d = binding::meaning_digest(&m);
        let g = groups.entry(d.clone()).or_insert_with(|| {
            order.push(d.clone());
            Group { body, unless, units: p.units.clone(), sources: vec![], id: None, provenance: None }
        });
        g.id = g.id.take().or(p.id);
        g.provenance = g.provenance.take().or(p.provenance);
        if !g.sources.contains(&p.source) {
            g.sources.push(p.source);
        }
    }
    let mut used: BTreeSet<String> = BTreeSet::new();
    for d in order {
        let mut g = groups.remove(&d).expect("grouped");
        // Strongest basis first; within it, sources a store enforces first.
        g.sources.sort_by(|a, b| {
            let key = |s: &RuleSource| (basis_rank(s.basis), s.enforced_by.is_none(), s.span.path.clone(), s.span.line);
            key(a).cmp(&key(b))
        });
        let mut id = g.id.clone().unwrap_or_else(|| candidate_id(&g.body, &g.unless));
        if !used.insert(id.clone()) {
            id = format!("{id}.{}", &d.hex()[..8]);
            used.insert(id.clone());
        }
        let prov = g.provenance.clone().unwrap_or_else(|| provenance_text(&g.sources));
        let Ok(rid) = Id::new(&id) else {
            out.notes.push(format!("candidate id {id} is not a valid id; skipped"));
            continue;
        };
        let rule = binding::version(rid, g.body, g.unless, g.units, IntentLevel::CandidateRule, &prov);
        let bindings = bindings(&rule, cat);
        let base = baseline(&rule, &found.seed);
        out.candidates.push(RuleCandidate { rule, sources: g.sources, bindings, baseline: base });
    }
    out
}
