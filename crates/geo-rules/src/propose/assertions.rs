//! Existing test assertions that can be read structurally (Python `assert`,
//! Jest/Vitest `expect`, Node `assert`), one line at a time.
//!
//! Only assertions about a value named like exactly one declared column are
//! lifted: an inequality with a number becomes a one-sided bound, membership
//! in a literal list a value domain, `is not None`/`not.toBeNull()` not-null.
//! An equality with a literal holds for the test's own fixture, not in
//! general, so it is rejected as fixture-scoped rather than proposed. A name
//! found in several tables is unbound. Everything else is counted as not
//! read; this reader does not follow variables, loops or helper functions.

use super::*;

fn literal(s: &str) -> Option<Value> {
    let s = s.trim();
    if let Some(q) = s
        .strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .or_else(|| s.strip_prefix('"').and_then(|x| x.strip_suffix('"')))
    {
        return (!q.contains(['\'', '"'])).then(|| Value::str(q));
    }
    match s {
        "True" | "true" => return Some(Value::Bool(true)),
        "False" | "false" => return Some(Value::Bool(false)),
        "None" | "null" | "undefined" => return Some(Value::Null),
        _ => {}
    }
    let (neg, d) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    let (i, f) = d.split_once('.').unwrap_or((d, ""));
    if i.is_empty() || !i.bytes().chain(f.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let i = i.trim_start_matches('0');
    let i = if i.is_empty() { "0" } else { i };
    let zero = i == "0" && f.bytes().all(|c| c == b'0');
    let sign = if neg && !zero { "-" } else { "" };
    Some(canonical_number(&if f.is_empty() {
        Value::Int(format!("{sign}{i}"))
    } else {
        Value::Dec(format!("{sign}{i}.{f}"))
    }))
}

/// The field an accessor names: `row["units"]`, `row.units`, `units`.
fn field(lhs: &str) -> Option<String> {
    let l = lhs.trim();
    let name = if let Some(x) = l.strip_suffix("\"]").or_else(|| l.strip_suffix("']")) {
        x.rsplit(['"', '\'']).next()?
    } else {
        l.rsplit('.').next()?
    };
    let ok = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    // A call or an expression is not a stored value.
    (ok && !l.contains(['(', ' ', '+', '*', '/'])).then(|| name.to_string())
}

/// Split at the first top-level occurrence of one of `ops` (outside quotes and brackets).
fn split_op<'a>(s: &'a str, ops: &[&'static str]) -> Option<(&'a str, &'static str, &'a str)> {
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, None::<u8>);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'\'' | b'"' | b'`' => quote = Some(c),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                _ if depth == 0 => {
                    if let Some(op) = ops.iter().find(|op| s[i..].starts_with(**op)) {
                        return Some((&s[..i], op, &s[i + op.len()..]));
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// Top-level comma-separated items of a bracketed literal list.
fn list(s: &str) -> Option<Vec<Value>> {
    let s = s.trim();
    let inner = s
        .strip_prefix('(')
        .and_then(|x| x.strip_suffix(')'))
        .or_else(|| s.strip_prefix('[').and_then(|x| x.strip_suffix(']')))
        .or_else(|| s.strip_prefix('{').and_then(|x| x.strip_suffix('}')))?;
    inner.split(',').map(str::trim).filter(|x| !x.is_empty()).map(literal).collect()
}

/// Text inside the first `name(...)` call starting at `s`, and the rest.
fn call<'a>(s: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let rest = s.strip_prefix(name)?.strip_prefix('(')?;
    let mut depth = 1;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&rest[..i], &rest[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

enum Claim {
    Bound(String, &'static str, Value),
    Domain(String, Vec<Value>),
    NotNull(String),
    Equals(String),
}

fn flip(op: &'static str) -> &'static str {
    match op {
        ">=" => "<=",
        "<=" => ">=",
        ">" => "<",
        "<" => ">",
        o => o,
    }
}

fn comparison(e: &str) -> Option<Claim> {
    let (l, op, r) = split_op(e, &[">=", "<=", "==", "!=", "===", ">", "<"])?;
    let op: &'static str = if op == "===" { "==" } else { op };
    let r = r.trim_start_matches('=');
    match (field(l), literal(r), literal(l), field(r)) {
        (Some(f), Some(v), _, _) if op == "==" => Some(Claim::Equals(f)).filter(|_| v != Value::Null),
        (Some(f), Some(v), _, _) if op != "!=" => Some(Claim::Bound(f, op, v)),
        (_, _, Some(v), Some(f)) if op != "!=" && op != "==" => Some(Claim::Bound(f, flip(op), v)),
        _ => None,
    }
}

fn python(line: &str) -> Option<Claim> {
    let e = line.strip_prefix("assert ")?;
    // `assert expr, "message"`
    let e = split_op(e, &[","]).map_or(e, |(x, _, _)| x).trim();
    if let Some((l, _, r)) = split_op(e, &[" is not None"]) {
        return r.trim().is_empty().then(|| field(l).map(Claim::NotNull)).flatten();
    }
    if let Some((l, _, r)) = split_op(e, &[" not in "]) {
        let _ = (l, r);
        return None;
    }
    if let Some((l, _, r)) = split_op(e, &[" in "]) {
        return Some(Claim::Domain(field(l)?, list(r)?));
    }
    comparison(e)
}

fn javascript(line: &str) -> Option<Claim> {
    if let Some((inner, rest)) = call(line, "expect") {
        let m = |name: &str| call(rest.trim_start_matches('.'), name).map(|(a, _)| a);
        let rest_t = rest.trim_start_matches('.');
        for (name, op) in [
            ("toBeGreaterThanOrEqual", ">="),
            ("toBeGreaterThan", ">"),
            ("toBeLessThanOrEqual", "<="),
            ("toBeLessThan", "<"),
        ] {
            if rest_t.starts_with(&format!("{name}(")) {
                return Some(Claim::Bound(field(inner)?, op, literal(m(name)?)?));
            }
        }
        for name in ["toBe", "toEqual", "toStrictEqual"] {
            if rest_t.starts_with(&format!("{name}(")) {
                return literal(m(name)?).filter(|v| *v != Value::Null).and_then(|_| field(inner).map(Claim::Equals));
            }
        }
        if rest_t.starts_with("not.toBeNull(") {
            return field(inner).map(Claim::NotNull);
        }
        if rest_t.starts_with("toContain(") {
            return Some(Claim::Domain(field(m("toContain")?)?, list(inner)?));
        }
        return None;
    }
    for name in ["assert.ok", "assert"] {
        if let Some((inner, _)) = call(line, name) {
            return comparison(inner);
        }
    }
    for name in ["assert.equal", "assert.strictEqual", "assert.deepStrictEqual"] {
        if let Some((inner, _)) = call(line, name) {
            let (l, _, r) = split_op(inner, &[","])?;
            return literal(r).filter(|v| *v != Value::Null).and_then(|_| field(l).map(Claim::Equals));
        }
    }
    None
}

fn is_assertion(line: &str) -> bool {
    line.starts_with("assert ")
        || line.starts_with("assert(")
        || line.starts_with("assert.")
        || line.starts_with("expect(")
}

/// Lift structural assertions from one test file.
pub fn analyze(path: &str, text: &str, cat: &Catalog) -> Found {
    let mut found = Found::default();
    let py = path.ends_with(".py");
    let mut unread = 0usize;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim().trim_end_matches(';');
        if !is_assertion(line) {
            continue;
        }
        let claim = if py { python(line) } else { javascript(line) };
        let Some(claim) = claim else {
            unread += 1;
            continue;
        };
        let name = match &claim {
            Claim::Bound(f, ..) | Claim::Domain(f, _) | Claim::NotNull(f) | Claim::Equals(f) => f.clone(),
        };
        let src = source(path, Some(n as u32 + 1), "test-assertion", RuleBasis::TestAssertion, line.to_string());
        let ns = match cat.columns_named(&name).as_slice() {
            [ns] => ns.clone(),
            [] => {
                unread += 1; // not about declared state
                continue;
            }
            many => {
                found.reject(
                    src,
                    RejectionClass::Unbound,
                    &name,
                    format!("{name} is a column of several tables ({})", many.join(", ")),
                );
                continue;
            }
        };
        let (_, _, table) = cat.table(&ns).expect("from the catalog");
        let column = &table.columns[&name];
        match claim {
            Claim::Equals(_) => found.reject(
                src,
                RejectionClass::FixtureScoped,
                format!("{ns}.{name}"),
                "an equality with a literal holds for this test's fixture, not in general",
            ),
            Claim::NotNull(_) => {
                found.proposals.push(Proposal::new(RuleBody::NotNull { ns, column: name }, vec![], src))
            }
            Claim::Domain(_, vals) => found.proposals.push(Proposal::new(
                RuleBody::ValueDomain {
                    ns,
                    column: name,
                    allowed: vals.into_iter().filter(|v| *v != Value::Null).collect(),
                },
                vec![],
                src,
            )),
            Claim::Bound(_, op, v) => {
                let strict = matches!(op, ">" | "<");
                let v = match (strict, &column.ty, v.as_i128()) {
                    (false, _, _) => v,
                    (true, ColType::Integer, Some(i)) => Value::int(if op == ">" { i + 1 } else { i - 1 }),
                    (true, _, _) => {
                        found.reject(
                            src,
                            RejectionClass::UnsupportedSemantics,
                            format!("{ns}.{name}"),
                            "a strict bound on a non-integer has no inclusive equivalent",
                        );
                        continue;
                    }
                };
                let (min, max) = if matches!(op, ">=" | ">") { (Some(v), None) } else { (None, Some(v)) };
                found.proposals.push(Proposal::new(RuleBody::NumericBound { ns, column: name, min, max }, vec![], src));
            }
        }
    }
    if unread > 0 {
        found.notes.push(format!("{path}: {unread} assertion(s) not read structurally or not about a declared column"));
    }
    found
}
