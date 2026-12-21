//! Conservative SQL classification for footprints and operation names.
//!
//! Recognizes the statement verb, the target table and a WHERE clause made
//! only of `column = $n` / `column = literal` terms joined by AND. Anything
//! else (OR, IN, ranges, functions, subqueries, CTEs, joins, COPY) is marked
//! `complex`, which callers turn into a predicate or unknown footprint: the
//! classifier never guesses a narrower footprint than it can justify.
//! A Geometer attribution carrier `/*geo:action=<id>*/` is extracted and
//! stripped so the forwarded statement is unchanged (see `strip_carrier`).

use geo_contracts::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Param(usize),
    Lit(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SqlInfo {
    /// Lower-case verb: select, insert, update, delete, begin, commit,
    /// rollback, savepoint, release, rollback_to, other...
    pub verb: String,
    /// Target table as written, unquoted (schema prefix removed).
    pub table: Option<String>,
    /// Equality terms of a simple WHERE clause.
    pub eq: Vec<(String, Operand)>,
    /// True when the statement's footprint cannot be derived exactly.
    pub complex: bool,
    /// Savepoint name for savepoint / release / rollback_to.
    pub savepoint: Option<String>,
    /// UPDATE assignments / single-row INSERT values; `None` operand means a
    /// computed value (e.g. `units = units - 1`) whose result is unknown.
    pub assign: Vec<(String, Option<Operand>)>,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Quoted(String),
    Str(String),
    Num(String),
    Param(usize),
    Sym(char),
}

fn tokenize(sql: &str) -> Vec<Tok> {
    let c: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut out = vec![];
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '-' && c.get(i + 1) == Some(&'-') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if ch == '\'' {
            let mut s = String::new();
            i += 1;
            while i < c.len() {
                if c[i] == '\'' && c.get(i + 1) == Some(&'\'') {
                    s.push('\'');
                    i += 2;
                } else if c[i] == '\'' {
                    i += 1;
                    break;
                } else {
                    s.push(c[i]);
                    i += 1;
                }
            }
            out.push(Tok::Str(s));
        } else if ch == '"' {
            let mut s = String::new();
            i += 1;
            while i < c.len() && c[i] != '"' {
                s.push(c[i]);
                i += 1;
            }
            i += 1;
            out.push(Tok::Quoted(s));
        } else if ch == '$' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit()) {
            i += 1;
            let s = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            out.push(Tok::Param(c[s..i].iter().collect::<String>().parse().unwrap_or(0)));
        } else if ch.is_ascii_digit() || (ch == '-' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let s = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            out.push(Tok::Num(c[s..i].iter().collect()));
        } else if ch.is_alphanumeric() || ch == '_' {
            let s = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_' || c[i] == '$') {
                i += 1;
            }
            out.push(Tok::Word(c[s..i].iter().collect()));
        } else {
            out.push(Tok::Sym(ch));
            i += 1;
        }
    }
    out
}

fn kw(t: Option<&Tok>, k: &str) -> bool {
    matches!(t, Some(Tok::Word(w)) if w.eq_ignore_ascii_case(k))
}

fn ident(t: Option<&Tok>) -> Option<String> {
    match t {
        Some(Tok::Word(w)) => Some(w.to_lowercase()),
        Some(Tok::Quoted(q)) => Some(q.clone()),
        _ => None,
    }
}

/// Table name at position `i` (handles `schema.table`); returns (name, next index).
fn table_at(t: &[Tok], i: usize) -> Option<(String, usize)> {
    let first = ident(t.get(i))?;
    if t.get(i + 1) == Some(&Tok::Sym('.')) {
        return ident(t.get(i + 2)).map(|n| (n, i + 3));
    }
    Some((first, i + 1))
}

const ENDERS: &[&str] = &["returning", "for", "limit", "order", "group", "having", "offset", "on", "union", "window"];

/// Parse `a = x AND b = y` starting at `i`; None if anything else appears
/// before a clause-ending keyword or the end.
fn where_eq(t: &[Tok], mut i: usize) -> Option<Vec<(String, Operand)>> {
    let mut v = vec![];
    loop {
        let col = ident(t.get(i))?;
        let mut j = i + 1;
        // table.column
        let col = if t.get(j) == Some(&Tok::Sym('.')) {
            j += 2;
            ident(t.get(i + 2))?
        } else {
            col
        };
        if t.get(j) != Some(&Tok::Sym('=')) {
            return None;
        }
        let operand = match t.get(j + 1)? {
            Tok::Param(n) => Operand::Param(*n),
            Tok::Str(s) => Operand::Lit(Value::Str(s.clone())),
            Tok::Num(n) if !n.contains('.') => Operand::Lit(Value::Int(n.trim_start_matches('+').to_string())),
            Tok::Num(n) => Operand::Lit(Value::Dec(n.clone())),
            Tok::Word(w) if w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false") => {
                Operand::Lit(Value::Bool(w.eq_ignore_ascii_case("true")))
            }
            _ => return None,
        };
        // Casts like $1::int are fine; anything else is not.
        let mut k = j + 2;
        if t.get(k) == Some(&Tok::Sym(':')) && t.get(k + 1) == Some(&Tok::Sym(':')) {
            k += 3;
        }
        v.push((col, operand));
        match t.get(k) {
            None | Some(Tok::Sym(';')) => return Some(v),
            Some(Tok::Word(w)) if w.eq_ignore_ascii_case("and") => i = k + 1,
            Some(Tok::Word(w)) if ENDERS.iter().any(|e| w.eq_ignore_ascii_case(e)) => return Some(v),
            _ => return None,
        }
    }
}

fn simple_operand(t: &Tok) -> Option<Operand> {
    match t {
        Tok::Param(n) => Some(Operand::Param(*n)),
        Tok::Str(s) => Some(Operand::Lit(Value::Str(s.clone()))),
        Tok::Num(n) if !n.contains('.') => Some(Operand::Lit(Value::Int(n.trim_start_matches('+').to_string()))),
        Tok::Num(n) => Some(Operand::Lit(Value::Dec(n.clone()))),
        Tok::Word(w) if w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false") => {
            Some(Operand::Lit(Value::Bool(w.eq_ignore_ascii_case("true"))))
        }
        Tok::Word(w) if w.eq_ignore_ascii_case("null") => Some(Operand::Lit(Value::Null)),
        _ => None,
    }
}

/// Split tokens [from, to) on top-level commas.
fn comma_groups(t: &[Tok], from: usize, to: usize) -> Vec<&[Tok]> {
    let (mut out, mut depth, mut start) = (vec![], 0i32, from);
    for i in from..to {
        match t[i] {
            Tok::Sym('(') => depth += 1,
            Tok::Sym(')') => depth -= 1,
            Tok::Sym(',') if depth == 0 => {
                out.push(&t[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < to {
        out.push(&t[start..to]);
    }
    out
}

/// One operand token, optionally followed by a `::type` cast.
fn group_operand(g: &[Tok]) -> Option<Operand> {
    let op = simple_operand(g.first()?)?;
    match g.len() {
        1 => Some(op),
        n if n >= 3 && g[1] == Tok::Sym(':') && g[2] == Tok::Sym(':') => Some(op),
        _ => None,
    }
}

fn find_kw(t: &[Tok], from: usize, k: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (i, x) in t.iter().enumerate().skip(from) {
        match x {
            Tok::Sym('(') => depth += 1,
            Tok::Sym(')') => depth -= 1,
            Tok::Word(w) if depth == 0 && w.eq_ignore_ascii_case(k) => return Some(i),
            _ => {}
        }
    }
    None
}

fn has_any(t: &[Tok], from: usize, words: &[&str]) -> bool {
    t.iter().skip(from).any(|x| matches!(x, Tok::Word(w) if words.iter().any(|k| w.eq_ignore_ascii_case(k))))
}

/// Extract (and report) the attribution carrier.
pub fn strip_carrier(sql: &str) -> (String, Option<String>) {
    let Some(start) = sql.find("/*geo:action=") else { return (sql.to_string(), None) };
    let Some(len) = sql[start..].find("*/") else { return (sql.to_string(), None) };
    let id = sql[start + "/*geo:action=".len()..start + len].trim().to_string();
    let mut out = String::with_capacity(sql.len());
    out.push_str(&sql[..start]);
    out.push_str(sql[start + len + 2..].trim_start());
    (out, Some(id))
}

/// Index after `INSERT INTO <table>`.
fn next_after_table(t: &[Tok]) -> usize {
    table_at(t, 2).map(|(_, n)| n).unwrap_or(t.len())
}

pub fn classify(sql: &str) -> SqlInfo {
    let t = tokenize(sql);
    let verb0 = match t.first() {
        Some(Tok::Word(w)) => w.to_lowercase(),
        _ => String::new(),
    };
    let mut info =
        SqlInfo { verb: verb0.clone(), table: None, eq: vec![], complex: true, savepoint: None, assign: vec![] };
    match verb0.as_str() {
        "begin" | "start" => info.verb = "begin".into(),
        "commit" | "end" => info.verb = "commit".into(),
        "abort" => info.verb = "rollback".into(),
        "rollback" => {
            // ROLLBACK [WORK|TRANSACTION] TO [SAVEPOINT] name
            if let Some(p) = t.iter().position(|x| matches!(x, Tok::Word(w) if w.eq_ignore_ascii_case("to"))) {
                info.verb = "rollback_to".into();
                let mut j = p + 1;
                if kw(t.get(j), "savepoint") {
                    j += 1;
                }
                info.savepoint = ident(t.get(j));
            }
        }
        "savepoint" => info.savepoint = ident(t.get(1)),
        "release" => {
            let j = if kw(t.get(1), "savepoint") { 2 } else { 1 };
            info.savepoint = ident(t.get(j));
        }
        "insert" => {
            if kw(t.get(1), "into")
                && let Some((tbl, _)) = table_at(&t, 2)
            {
                info.table = Some(tbl);
                // An insert writes a new row; its identity comes from values or
                // RETURNING, not from a predicate.
                info.complex = has_any(&t, 2, &["select", "on"]);
                // INSERT INTO t (a, b) VALUES (x, y): single row only.
                if let Some(Tok::Sym('(')) = t.get(next_after_table(&t))
                    && let Some(close) = (next_after_table(&t)..t.len()).find(|&i| t[i] == Tok::Sym(')'))
                    && let Some(v) = find_kw(&t, close + 1, "values")
                    && t.get(v + 1) == Some(&Tok::Sym('('))
                {
                    let cols: Vec<Option<String>> =
                        comma_groups(&t, next_after_table(&t) + 1, close).iter().map(|g| ident(g.first())).collect();
                    let mut depth = 0;
                    let vend = (v + 1..t.len()).find(|&i| {
                        match t[i] {
                            Tok::Sym('(') => depth += 1,
                            Tok::Sym(')') => depth -= 1,
                            _ => {}
                        }
                        depth == 0
                    });
                    let single_row = vend.is_some_and(|e| t.get(e + 1) != Some(&Tok::Sym(',')));
                    if let (Some(e), true) = (vend, single_row) {
                        let vals = comma_groups(&t, v + 2, e);
                        if vals.len() == cols.len() {
                            for (c, g) in cols.into_iter().zip(vals) {
                                if let Some(c) = c {
                                    info.assign.push((c, group_operand(g)));
                                }
                            }
                        }
                    }
                }
            }
        }
        "update" => {
            let start = if kw(t.get(1), "only") { 2 } else { 1 };
            if let Some((tbl, next)) = table_at(&t, start) {
                info.table = Some(tbl);
                if let Some(set) = find_kw(&t, next, "set") {
                    let end = ["where", "from", "returning"]
                        .iter()
                        .filter_map(|k| find_kw(&t, set + 1, k))
                        .min()
                        .unwrap_or(t.len());
                    for g in comma_groups(&t, set + 1, end) {
                        if let (Some(col), Some(Tok::Sym('='))) = (ident(g.first()), g.get(1)) {
                            info.assign.push((col, group_operand(&g[2..])));
                        }
                    }
                }
                if let Some(w) = find_kw(&t, next, "where") {
                    let from_join = find_kw(&t, next, "from").is_some_and(|f| f < w);
                    if !from_join && let Some(eq) = where_eq(&t, w + 1) {
                        info.eq = eq;
                        info.complex = false;
                    }
                }
            }
        }
        "delete" => {
            if kw(t.get(1), "from")
                && let Some((tbl, next)) = table_at(&t, 2)
            {
                info.table = Some(tbl);
                if let Some(w) = find_kw(&t, next, "where")
                    && !has_any(&t, next, &["using"])
                    && let Some(eq) = where_eq(&t, w + 1)
                {
                    info.eq = eq;
                    info.complex = false;
                }
            }
        }
        "select" => {
            if let Some(f) = find_kw(&t, 1, "from")
                && let Some((tbl, next)) = table_at(&t, f + 1)
            {
                info.table = Some(tbl);
                let joins = has_any(&t, next, &["join"]) || t.get(next) == Some(&Tok::Sym(','));
                if !joins {
                    match find_kw(&t, next, "where") {
                        Some(w) => {
                            if let Some(eq) = where_eq(&t, w + 1) {
                                info.eq = eq;
                                info.complex = false;
                            }
                        }
                        // Full-table read: predicate "true" (still exact about scope).
                        None => info.complex = false,
                    }
                }
            } else if find_kw(&t, 1, "from").is_none() {
                // SELECT 1, SELECT now(): no table access.
                info.complex = false;
            }
        }
        _ => {}
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_statements() {
        let u = classify("UPDATE stock SET units = units - $1 WHERE sku = $2 RETURNING units");
        assert_eq!((u.verb.as_str(), u.table.as_deref(), u.complex), ("update", Some("stock"), false));
        assert_eq!(u.eq, vec![("sku".into(), Operand::Param(2))]);
        let s = classify(
            r#"SELECT "id", "label" FROM "public"."Seat" WHERE "Seat"."showId" = $1 AND "Seat"."seatId" = $2 LIMIT $3"#,
        );
        assert_eq!(s.table.as_deref(), Some("Seat"));
        assert_eq!(s.eq, vec![("showId".into(), Operand::Param(1)), ("seatId".into(), Operand::Param(2))]);
        let i = classify("INSERT INTO orders (sku, qty) VALUES ($1, $2) RETURNING id");
        assert_eq!((i.verb.as_str(), i.table.as_deref(), i.complex), ("insert", Some("orders"), false));
        let d = classify("DELETE FROM audit WHERE id = 7");
        assert_eq!(d.eq, vec![("id".into(), Operand::Lit(Value::Int("7".into())))]);
    }

    #[test]
    fn assignments_and_insert_values() {
        let u = classify("UPDATE \"Booking\" SET \"status\" = $1, \"updatedAt\" = $2 WHERE \"id\" = $3");
        assert_eq!(
            u.assign,
            vec![("status".into(), Some(Operand::Param(1))), ("updatedAt".into(), Some(Operand::Param(2)))]
        );
        let c = classify("UPDATE stock SET units = units - $1 WHERE sku = $2");
        assert_eq!(c.assign, vec![("units".into(), None)], "computed values are unknown, never guessed");
        let i = classify("INSERT INTO orders (sku, qty) VALUES ($1, $2::int) RETURNING id");
        assert_eq!(i.assign, vec![("sku".into(), Some(Operand::Param(1))), ("qty".into(), Some(Operand::Param(2)))]);
        let m = classify("INSERT INTO t (a) VALUES (1), (2)");
        assert!(m.assign.is_empty(), "multi-row inserts are not reduced to one row");
    }

    #[test]
    fn complex_statements_are_never_narrowed() {
        for sql in [
            "UPDATE stock SET units = 0 WHERE sku IN ($1, $2)",
            "UPDATE stock SET units = 0 WHERE sku = $1 OR sku = $2",
            "SELECT * FROM a JOIN b ON a.id = b.id WHERE a.id = 1",
            "DELETE FROM x WHERE id > 3",
            "WITH t AS (SELECT 1) SELECT * FROM t",
            "COPY stock FROM STDIN",
            "UPDATE stock SET units = 1 FROM other WHERE stock.sku = other.sku",
        ] {
            assert!(classify(sql).complex, "{sql}");
        }
        assert!(!classify("SELECT * FROM stock").complex, "full-table read has an exact scope");
    }

    #[test]
    fn transaction_control_and_savepoints() {
        assert_eq!(classify("BEGIN").verb, "begin");
        assert_eq!(classify("START TRANSACTION ISOLATION LEVEL SERIALIZABLE").verb, "begin");
        let r = classify("ROLLBACK TO SAVEPOINT sp_1");
        assert_eq!((r.verb.as_str(), r.savepoint.as_deref()), ("rollback_to", Some("sp_1")));
        assert_eq!(classify("rollback").verb, "rollback");
        assert_eq!(classify("SAVEPOINT \"p1\"").savepoint.as_deref(), Some("p1"));
        assert_eq!(classify("RELEASE SAVEPOINT p1").savepoint.as_deref(), Some("p1"));
    }

    #[test]
    fn carrier_is_extracted_and_removed() {
        let (sql, id) = strip_carrier("/*geo:action=act-7*/ UPDATE stock SET units = 1 WHERE sku = $1");
        assert_eq!(id.as_deref(), Some("act-7"));
        assert_eq!(sql, "UPDATE stock SET units = 1 WHERE sku = $1");
        assert_eq!(strip_carrier("SELECT 1").1, None);
    }
}
