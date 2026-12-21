//! Reference semantics for declared store constraints (plan R8a): SQL
//! three-valued predicate evaluation for CHECK constraints, and whether a
//! table state satisfies NOT NULL, UNIQUE and FOREIGN KEY (MATCH SIMPLE).
//!
//! Deliberately direct: pairwise comparisons, no canonical keys, no
//! grouping. The rule pipeline (geo-rules) compiles declared constraints to
//! typed rules; its results are compared against these definitions.

use geo_contracts::Value;
use geo_contracts::value::compare_numeric;
use std::cmp::Ordering;
use std::collections::BTreeMap;

pub type Row = BTreeMap<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl CmpOp {
    pub fn sql(self) -> &'static str {
        match self {
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
            CmpOp::Eq => "=",
            CmpOp::Ne => "<>",
        }
    }
}

/// A CHECK predicate over one row.
#[derive(Debug, Clone)]
pub enum Pred {
    /// `col op literal`
    Cmp(String, CmpOp, Value),
    /// `left = right` (two columns)
    ColEq(String, String),
    /// `col BETWEEN lo AND hi`
    Between(String, Value, Value),
    /// `col IN (values)`
    In(String, Vec<Value>),
    IsNull(String),
    IsNotNull(String),
    And(Box<Pred>, Box<Pred>),
    Or(Box<Pred>, Box<Pred>),
}

/// SQL comparison of two non-null values: numbers by value, text by bytes.
fn cmp(a: &Value, b: &Value) -> Option<Ordering> {
    if let Some(o) = compare_numeric(a, b) {
        return Some(o);
    }
    match (a, b) {
        (Value::Str(x), Value::Str(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn get<'a>(row: &'a Row, col: &str) -> Option<&'a Value> {
    match row.get(col) {
        None | Some(Value::Null) | Some(Value::Absent) => None,
        Some(v) => Some(v),
    }
}

fn and3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

fn or3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// SQL three-valued evaluation: `Some(true)`, `Some(false)` or `None`
/// (unknown: a null took part in a comparison).
pub fn eval(p: &Pred, row: &Row) -> Option<bool> {
    match p {
        Pred::Cmp(c, op, lit) => {
            let o = cmp(get(row, c)?, lit)?;
            Some(match op {
                CmpOp::Lt => o == Ordering::Less,
                CmpOp::Le => o != Ordering::Greater,
                CmpOp::Gt => o == Ordering::Greater,
                CmpOp::Ge => o != Ordering::Less,
                CmpOp::Eq => o == Ordering::Equal,
                CmpOp::Ne => o != Ordering::Equal,
            })
        }
        Pred::ColEq(a, b) => Some(cmp(get(row, a)?, get(row, b)?)? == Ordering::Equal),
        Pred::Between(c, lo, hi) => {
            let v = get(row, c)?;
            and3(Some(cmp(v, lo)? != Ordering::Less), Some(cmp(v, hi)? != Ordering::Greater))
        }
        Pred::In(c, list) => {
            let v = get(row, c)?;
            Some(list.iter().any(|x| cmp(v, x) == Some(Ordering::Equal)))
        }
        Pred::IsNull(c) => Some(get(row, c).is_none()),
        Pred::IsNotNull(c) => Some(get(row, c).is_some()),
        Pred::And(a, b) => and3(eval(a, row), eval(b, row)),
        Pred::Or(a, b) => or3(eval(a, row), eval(b, row)),
    }
}

/// A CHECK constraint rejects a row only when its predicate is false.
pub fn check_accepts(p: &Pred, row: &Row) -> bool {
    eval(p, row) != Some(false)
}

pub fn not_null_accepts(rows: &[Row], col: &str) -> bool {
    rows.iter().all(|r| get(r, col).is_some())
}

/// Two rows conflict when every key column is non-null in both and equal.
pub fn unique_accepts(rows: &[Row], cols: &[String]) -> bool {
    let same = |a: &Row, b: &Row| {
        cols.iter().all(|c| match (get(a, c), get(b, c)) {
            (Some(x), Some(y)) => cmp(x, y) == Some(Ordering::Equal),
            _ => false,
        })
    };
    for (i, a) in rows.iter().enumerate() {
        for b in &rows[i + 1..] {
            if same(a, b) {
                return false;
            }
        }
    }
    true
}

/// MATCH SIMPLE: a referencing row with any null key column is accepted;
/// otherwise some target row must match every column.
pub fn fk_accepts(rows: &[Row], cols: &[String], targets: &[Row], target_cols: &[String]) -> bool {
    rows.iter().all(|r| {
        if cols.iter().any(|c| get(r, c).is_none()) {
            return true;
        }
        targets.iter().any(|t| {
            cols.iter().zip(target_cols).all(|(c, tc)| match (get(r, c), get(t, tc)) {
                (Some(x), Some(y)) => cmp(x, y) == Some(Ordering::Equal),
                _ => false,
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kv: &[(&str, Value)]) -> Row {
        kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn check_passes_when_its_predicate_is_unknown() {
        let p = Pred::Or(
            Box::new(Pred::Cmp("kind".into(), CmpOp::Eq, Value::str("fee"))),
            Box::new(Pred::Cmp("units".into(), CmpOp::Ge, Value::int(0))),
        );
        assert!(check_accepts(&p, &row(&[("kind", Value::str("fee")), ("units", Value::int(-1))])));
        assert!(!check_accepts(&p, &row(&[("kind", Value::str("sale")), ("units", Value::int(-1))])));
        // NULL OR FALSE is unknown: the CHECK accepts the row.
        assert!(check_accepts(&p, &row(&[("kind", Value::Null), ("units", Value::int(-1))])));
        assert!(check_accepts(&p, &row(&[("kind", Value::str("sale")), ("units", Value::Null)])));
        let dec = Pred::Cmp("x".into(), CmpOp::Le, Value::Dec("5.00".into()));
        assert!(check_accepts(&dec, &row(&[("x", Value::int(5))])));
    }

    #[test]
    fn keys_with_nulls_are_distinct_and_reference_nothing() {
        let cols = vec!["a".to_string(), "b".to_string()];
        let r = |a: Value, b: Value| row(&[("a", a), ("b", b)]);
        assert!(unique_accepts(&[r(Value::int(1), Value::Null), r(Value::int(1), Value::Null)], &cols));
        assert!(!unique_accepts(
            &[r(Value::int(1), Value::str("x")), r(Value::Dec("1.0".into()), Value::str("x"))],
            &cols
        ));
        let t = vec![row(&[("id", Value::int(1))])];
        let fk = |v: Value| fk_accepts(&[row(&[("p", v)])], &["p".into()], &t, &["id".into()]);
        assert!(fk(Value::int(1)) && fk(Value::Null) && !fk(Value::int(2)));
        assert!(!not_null_accepts(&[row(&[("a", Value::Null)])], "a"));
        assert!(!not_null_accepts(&[row(&[])], "a"), "an absent column is not a value");
    }
}
