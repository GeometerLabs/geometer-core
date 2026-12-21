//! SQL schema and seed files -> declared constraints and seed rows.
//!
//! Reads CREATE TABLE (column types, NOT NULL, DEFAULT, PRIMARY KEY, UNIQUE,
//! REFERENCES/FOREIGN KEY, CHECK), CREATE TYPE ... AS ENUM, CREATE UNIQUE
//! INDEX, the common ALTER TABLE forms (ADD/DROP CONSTRAINT, ADD/DROP COLUMN,
//! SET/DROP NOT NULL) and DROP TABLE, in file order, then compiles the
//! constraints that remain. INSERT ... VALUES with literals gives the seed
//! state. Constraints no rule family expresses exactly are rejected as
//! unsupported with their text; nothing is approximated.
//!
//! CHECK compilation keeps SQL's three-valued semantics: a CHECK rejects a
//! row only when its expression is false. `e OR core` with `e` of the form
//! `col = literal` or `col IS NULL` becomes `core` with `e` as an `unless`
//! exemption (plus a null exemption when `col` is nullable, since a null
//! comparison makes the disjunction unknown, which the store accepts).

use super::*;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Quoted(String),
    Str(String),
    Num(String),
    Sym(&'static str),
    Other,
}

#[derive(Debug, Clone)]
struct T {
    tok: Tok,
    line: u32,
    start: usize,
    end: usize,
}

const SYMS: &[&str] =
    &["::", "<=", ">=", "<>", "!=", "||", "(", ")", ",", ";", ".", "=", "<", ">", "+", "-", "*", "/", "[", "]", "%"];

fn lex(text: &str) -> Vec<T> {
    let b = text.as_bytes();
    let (mut i, mut line) = (0usize, 1u32);
    let mut out = vec![];
    while i < b.len() {
        let c = b[i];
        let start = i;
        let l0 = line;
        if c == b'\n' {
            line += 1;
            i += 1;
        } else if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if c == b'\'' || ((c == b'E' || c == b'e') && b.get(i + 1) == Some(&b'\'')) {
            if c != b'\'' {
                i += 1;
            }
            i += 1;
            let mut s = String::new();
            let mut from = i;
            loop {
                if i >= b.len() {
                    s.push_str(&text[from..]);
                    break;
                }
                if b[i] == b'\'' {
                    s.push_str(&text[from..i]);
                    if b.get(i + 1) == Some(&b'\'') {
                        s.push('\'');
                        i += 2;
                        from = i;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            out.push(T { tok: Tok::Str(s), line: l0, start, end: i });
        } else if c == b'"' {
            i += 1;
            let from = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            let s = text[from..i.min(b.len())].to_string();
            i = (i + 1).min(b.len());
            out.push(T { tok: Tok::Quoted(s), line: l0, start, end: i });
        } else if c == b'$' {
            // Dollar-quoted body ($$...$$ or $tag$...$tag$): skipped as one token.
            let tag_end = text[i + 1..].find('$').map(|p| i + 1 + p);
            match tag_end {
                Some(te) if text[i + 1..te].chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') => {
                    let tag = &text[i..=te];
                    let body_end = text[te + 1..].find(tag).map(|p| te + 1 + p + tag.len()).unwrap_or(b.len());
                    line += text[i..body_end].matches('\n').count() as u32;
                    i = body_end;
                    out.push(T { tok: Tok::Other, line: l0, start, end: i });
                }
                _ => {
                    i += 1;
                    out.push(T { tok: Tok::Other, line: l0, start, end: i });
                }
            }
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                i += 1;
                if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            out.push(T { tok: Tok::Num(text[start..i].to_string()), line: l0, start, end: i });
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(T { tok: Tok::Word(text[start..i].to_string()), line: l0, start, end: i });
        } else if let Some(s) = SYMS.iter().find(|s| text[i..].starts_with(**s)) {
            i += s.len();
            out.push(T { tok: Tok::Sym(s), line: l0, start, end: i });
        } else {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            out.push(T { tok: Tok::Other, line: l0, start, end: i });
        }
    }
    out
}

/// Split into statements at top-level semicolons.
fn statements(toks: Vec<T>) -> Vec<Vec<T>> {
    let mut out = vec![];
    let mut cur = vec![];
    let mut depth = 0i32;
    for t in toks {
        match t.tok {
            Tok::Sym("(") => depth += 1,
            Tok::Sym(")") => depth -= 1,
            Tok::Sym(";") if depth <= 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                depth = 0;
                continue;
            }
            _ => {}
        }
        cur.push(t);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct P<'a> {
    t: &'a [T],
    i: usize,
}

impl<'a> P<'a> {
    fn new(t: &'a [T]) -> P<'a> {
        P { t, i: 0 }
    }
    fn peek(&self) -> Option<&'a Tok> {
        self.t.get(self.i).map(|t| &t.tok)
    }
    fn at_end(&self) -> bool {
        self.i >= self.t.len()
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(k))
    }
    fn is_kw_at(&self, off: usize, k: &str) -> bool {
        matches!(self.t.get(self.i + off).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(k))
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        if self.is_kw(k) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn eat_kws(&mut self, ks: &[&str]) -> bool {
        if ks.iter().enumerate().all(|(o, k)| self.is_kw_at(o, k)) {
            self.i += ks.len();
            true
        } else {
            false
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn ident(&mut self) -> Option<String> {
        let r = match self.peek()? {
            Tok::Word(w) => w.to_ascii_lowercase(),
            Tok::Quoted(q) => q.clone(),
            _ => return None,
        };
        self.i += 1;
        Some(r)
    }
    /// `name`, `schema.name`; the default `public` schema is dropped.
    fn name(&mut self) -> Option<String> {
        let first = self.ident()?;
        if self.is_sym(".") {
            self.i += 1;
            let second = self.ident()?;
            return Some(if first == "public" { second } else { format!("{first}.{second}") });
        }
        Some(first)
    }
    /// Skip a balanced parenthesized group starting at `(`; returns its inner tokens.
    fn group(&mut self) -> Option<&'a [T]> {
        if !self.is_sym("(") {
            return None;
        }
        let start = self.i + 1;
        let mut depth = 0;
        while let Some(t) = self.peek() {
            match t {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => {
                    depth -= 1;
                    if depth == 0 {
                        self.i += 1;
                        return Some(&self.t[start..self.i - 1]);
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
        Some(&self.t[start..])
    }
    fn name_list(&mut self) -> Option<Vec<String>> {
        let inner = self.group()?;
        let mut p = P::new(inner);
        let mut out = vec![];
        while !p.at_end() {
            out.push(p.ident()?);
            // Index options such as ASC/DESC/COLLATE are not part of the key.
            while !p.at_end() && !p.is_sym(",") {
                p.i += 1;
            }
            p.eat_sym(",");
        }
        Some(out)
    }
}

/// Split tokens at depth-0 commas.
fn split_commas(t: &[T]) -> Vec<&[T]> {
    let mut out = vec![];
    let (mut depth, mut from) = (0i32, 0usize);
    for (i, x) in t.iter().enumerate() {
        match x.tok {
            Tok::Sym("(") | Tok::Sym("[") => depth += 1,
            Tok::Sym(")") | Tok::Sym("]") => depth -= 1,
            Tok::Sym(",") if depth == 0 => {
                out.push(&t[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    if from < t.len() {
        out.push(&t[from..]);
    }
    out
}

// ------------------------------------------------------------ expressions

#[derive(Debug, Clone, PartialEq)]
enum Opd {
    Col(String),
    Lit(Value),
    Other,
}

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Or(Vec<Expr>),
    And(Vec<Expr>),
    Not(Box<Expr>),
    /// A bare operand (a parenthesized column or literal before its predicate).
    Opd(Opd),
    Cmp(Opd, &'static str, Opd),
    Between(Opd, Opd, Opd, bool),
    In(Opd, Vec<Opd>, bool),
    /// `IS NULL` (false) or `IS NOT NULL` (true).
    IsNull(Opd, bool),
    Other,
}

const CMP: &[&str] = &["=", "<>", "!=", "<", "<=", ">", ">="];

/// An exact number from SQL numeric text (no exponent forms).
fn number(s: &str, neg: bool) -> Option<Value> {
    let (i, f) = s.split_once('.').unwrap_or((s, ""));
    if (i.is_empty() && f.is_empty()) || !i.bytes().chain(f.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let digits = i.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let zero = digits == "0" && f.bytes().all(|c| c == b'0');
    let sign = if neg && !zero { "-" } else { "" };
    Some(if f.is_empty() { Value::Int(format!("{sign}{digits}")) } else { Value::Dec(format!("{sign}{digits}.{f}")) })
}

impl<'a> P<'a> {
    fn skip_cast(&mut self) {
        while self.eat_sym("::") {
            // Type words, optional (args), optional [].
            while matches!(self.peek(), Some(Tok::Word(_)) | Some(Tok::Quoted(_))) {
                self.i += 1;
                if self.is_sym(".") {
                    self.i += 1;
                }
            }
            if self.is_sym("(") {
                self.group();
            }
            while self.eat_sym("[") {
                self.eat_sym("]");
            }
        }
    }

    fn operand(&mut self) -> Opd {
        let neg = self.eat_sym("-");
        let o = match self.peek() {
            Some(Tok::Num(n)) => {
                let v = number(n, neg);
                self.i += 1;
                v.map_or(Opd::Other, Opd::Lit)
            }
            _ if neg => Opd::Other,
            Some(Tok::Str(s)) => {
                let v = Value::Str(s.clone());
                self.i += 1;
                Opd::Lit(v)
            }
            Some(Tok::Word(w)) if w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false") => {
                let v = Value::Bool(w.eq_ignore_ascii_case("true"));
                self.i += 1;
                Opd::Lit(v)
            }
            Some(Tok::Word(w)) if w.eq_ignore_ascii_case("null") => {
                self.i += 1;
                Opd::Lit(Value::Null)
            }
            Some(Tok::Word(_)) | Some(Tok::Quoted(_)) => {
                let mut name = self.ident().unwrap_or_default();
                while self.is_sym(".") {
                    self.i += 1;
                    name = self.ident().unwrap_or_default();
                }
                if self.is_sym("(") {
                    self.group(); // a function call
                    Opd::Other
                } else {
                    Opd::Col(name)
                }
            }
            _ => {
                self.i += 1;
                Opd::Other
            }
        };
        self.skip_cast();
        // Arithmetic or concatenation makes the operand an expression.
        if matches!(self.peek(), Some(Tok::Sym("+" | "-" | "*" | "/" | "||" | "%"))) {
            self.i += 1;
            self.operand();
            return Opd::Other;
        }
        o
    }

    /// Items of `ARRAY[...]` (possibly parenthesized and cast) or a `(...)` list.
    fn array_items(&mut self) -> Option<Vec<Opd>> {
        if self.is_sym("(") {
            let inner = self.group()?;
            self.skip_cast();
            let mut p = P::new(inner);
            if p.is_kw("array") || p.is_sym("(") {
                let items = p.array_items()?;
                return p.at_end().then_some(items);
            }
            return Some(split_commas(inner).into_iter().map(|x| P::new(x).whole_operand()).collect());
        }
        if self.eat_kw("array") && self.is_sym("[") {
            let start = self.i + 1;
            let mut depth = 0;
            while let Some(t) = self.peek() {
                match t {
                    Tok::Sym("[") => depth += 1,
                    Tok::Sym("]") => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                self.i += 1;
            }
            let inner = &self.t[start..self.i.min(self.t.len())];
            self.eat_sym("]");
            self.skip_cast();
            return Some(split_commas(inner).into_iter().map(|x| P::new(x).whole_operand()).collect());
        }
        None
    }

    fn whole_operand(&mut self) -> Opd {
        let o = self.operand();
        if self.at_end() { o } else { Opd::Other }
    }

    fn expr(&mut self) -> Expr {
        let mut xs = vec![self.and_expr()];
        while self.eat_kw("or") {
            xs.push(self.and_expr());
        }
        if xs.len() == 1 { xs.pop().unwrap() } else { Expr::Or(xs) }
    }

    fn and_expr(&mut self) -> Expr {
        let mut xs = vec![self.not_expr()];
        while self.eat_kw("and") {
            xs.push(self.not_expr());
        }
        if xs.len() == 1 { xs.pop().unwrap() } else { Expr::And(xs) }
    }

    fn not_expr(&mut self) -> Expr {
        if self.eat_kw("not") {
            return Expr::Not(Box::new(self.not_expr()));
        }
        self.pred()
    }

    fn pred(&mut self) -> Expr {
        let left = if self.is_sym("(") {
            let Some(inner) = self.group() else { return Expr::Other };
            let mut p = P::new(inner);
            let e = p.expr();
            if !p.at_end() {
                return Expr::Other;
            }
            self.skip_cast();
            match e {
                Expr::Opd(o) => o,
                e => return e,
            }
        } else {
            self.operand()
        };
        if let Some(Tok::Sym(op)) = self.peek()
            && let Some(op) = CMP.iter().find(|c| *c == op)
        {
            self.i += 1;
            if self.is_kw("any") || self.is_kw("all") {
                let any = self.is_kw("any");
                self.i += 1;
                let Some(items) = self.array_items() else { return Expr::Other };
                return if any && *op == "=" { Expr::In(left, items, false) } else { Expr::Other };
            }
            let right = if self.is_sym("(") {
                match self.pred() {
                    Expr::Opd(o) => o,
                    _ => return Expr::Other,
                }
            } else {
                self.operand()
            };
            return Expr::Cmp(left, op, right);
        }
        let negated = if self.is_kw("not") && (self.is_kw_at(1, "between") || self.is_kw_at(1, "in")) {
            self.i += 1;
            true
        } else {
            false
        };
        if self.eat_kw("between") {
            let lo = self.operand();
            if !self.eat_kw("and") {
                return Expr::Other;
            }
            let hi = self.operand();
            return Expr::Between(left, lo, hi, negated);
        }
        if self.eat_kw("in") {
            let Some(items) = self.array_items() else { return Expr::Other };
            return Expr::In(left, items, negated);
        }
        if self.eat_kw("is") {
            let not = self.eat_kw("not");
            if self.eat_kw("null") {
                return Expr::IsNull(left, not);
            }
            return Expr::Other;
        }
        Expr::Opd(left)
    }
}

fn parse_expr(t: &[T]) -> Expr {
    let mut p = P::new(t);
    let e = p.expr();
    if p.at_end() { e } else { Expr::Other }
}

fn flatten_and(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::And(xs) => xs.iter().flat_map(flatten_and).collect(),
        e => vec![e],
    }
}

fn flatten_or(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Or(xs) => xs.iter().flat_map(flatten_or).collect(),
        e => vec![e],
    }
}

fn mirror(op: &'static str) -> &'static str {
    match op {
        "<" => ">",
        "<=" => ">=",
        ">" => "<",
        ">=" => "<=",
        o => o,
    }
}

/// Integer floor/ceil of an exact number.
fn floor_ceil(v: &Value, ceil: bool) -> Option<Value> {
    match v {
        Value::Int(_) => Some(v.clone()),
        Value::Dec(s) => {
            let (i, f) = s.split_once('.')?;
            let n: i128 = i.parse().ok()?;
            let frac = f.bytes().any(|c| c != b'0');
            let neg = s.starts_with('-');
            let r = match (frac, ceil, neg) {
                (false, _, _) => n,
                (true, true, false) => n + 1,
                (true, true, true) => n,
                (true, false, false) => n,
                (true, false, true) => n - 1,
            };
            Some(Value::int(r))
        }
        _ => None,
    }
}

/// A literal as the column holds it: numeric text for number columns.
fn coerce(c: &Column, v: Value) -> Value {
    match (&c.ty, &v) {
        (t, Value::Str(s)) if t.numeric() => number(s.trim_start_matches('-'), s.starts_with('-')).unwrap_or(v),
        (ColType::Bool, Value::Str(s)) if matches!(s.to_ascii_lowercase().as_str(), "t" | "true" | "f" | "false") => {
            Value::Bool(matches!(s.to_ascii_lowercase().as_str(), "t" | "true"))
        }
        _ => v,
    }
}

type Core = (RuleBody, Vec<Condition>);

/// One constraint atom -> rule bodies (with extra null exemptions).
fn core(e: &Expr, ns: &str, t: &Table) -> Result<Vec<Core>, Reject> {
    let col =
        |c: &str| t.columns.get(c).ok_or_else(|| (RejectionClass::UnknownColumn, format!("{ns} has no column {c}")));
    let unsupported = |why: &str| Err((RejectionClass::UnsupportedSemantics, why.to_string()));
    let bound = |c: &str, op: &str, k: &Value| -> Result<Vec<Core>, Reject> {
        let column = col(c)?;
        if !column.ty.numeric() {
            return unsupported(&format!("an ordering on {c} ({}) has no rule family", column.ty.name()));
        }
        let k = coerce(column, k.clone());
        if !matches!(k, Value::Int(_) | Value::Dec(_)) {
            return Err((RejectionClass::TypeMismatch, format!("{c} is compared with a non-number")));
        }
        let strict = matches!(op, "<" | ">");
        let (min, max) = match (op, column.ty == ColType::Integer) {
            (">=", true) => (floor_ceil(&k, true), None),
            ("<=", true) => (None, floor_ceil(&k, false)),
            (">", true) => (floor_ceil(&k, false).and_then(|v| v.as_i128()).map(|n| Value::int(n + 1)), None),
            ("<", true) => (None, floor_ceil(&k, true).and_then(|v| v.as_i128()).map(|n| Value::int(n - 1))),
            (_, false) if strict => {
                return unsupported(&format!(
                    "a strict bound on {c} ({}) has no inclusive equivalent",
                    column.ty.name()
                ));
            }
            (">=", false) => (Some(k), None),
            (_, false) => (None, Some(k)),
            _ => unreachable!(),
        };
        Ok(vec![(RuleBody::NumericBound { ns: ns.into(), column: c.into(), min, max }, vec![])])
    };
    let domain = |c: &str, items: &[Opd]| -> Result<Vec<Core>, Reject> {
        let column = col(c)?;
        let mut vals = vec![];
        for i in items {
            match i {
                // `x IN (.., NULL)` is never false for a non-null x: it rejects nothing.
                Opd::Lit(Value::Null) => return unsupported("a list with NULL never rejects a row"),
                Opd::Lit(v) => vals.push(coerce(column, v.clone())),
                _ => return unsupported("a domain with a non-literal value"),
            }
        }
        Ok(vec![(RuleBody::ValueDomain { ns: ns.into(), column: c.into(), allowed: vals }, vec![])])
    };
    match e {
        Expr::Cmp(Opd::Col(c), op, Opd::Lit(k)) | Expr::Cmp(Opd::Lit(k), op, Opd::Col(c)) => {
            let op: &'static str = if matches!(e, Expr::Cmp(Opd::Lit(_), ..)) { mirror(op) } else { op };
            match op {
                "<" | "<=" | ">" | ">=" => bound(c, op, k),
                "=" if !matches!(k, Value::Null) => domain(c, &[Opd::Lit(k.clone())]),
                "=" => unsupported("= NULL is never true"),
                _ => unsupported(&format!("{c} {op} a value: no rule family forbids one value")),
            }
        }
        Expr::Cmp(Opd::Col(a), "=", Opd::Col(b)) => {
            let (ca, cb) = (col(a)?, col(b)?);
            let mut nulls = vec![];
            for (n, c) in [(a, ca), (b, cb)] {
                if c.nullable {
                    nulls.push(Condition { column: n.clone(), equals: Value::Null });
                }
            }
            Ok(vec![(RuleBody::RowInvariant { ns: ns.into(), when: vec![], left: a.clone(), right: b.clone() }, nulls)])
        }
        Expr::Between(Opd::Col(c), Opd::Lit(lo), Opd::Lit(hi), false) => {
            let mut v = bound(c, ">=", lo)?;
            v.extend(bound(c, "<=", hi)?);
            Ok(v)
        }
        Expr::In(Opd::Col(c), items, false) => domain(c, items),
        Expr::IsNull(Opd::Col(c), true) => {
            col(c)?;
            Ok(vec![(RuleBody::NotNull { ns: ns.into(), column: c.clone() }, vec![])])
        }
        _ => unsupported("not a comparison of one column with literals"),
    }
}

/// `col = literal` or `col IS NULL` inside a disjunction: an exemption.
fn exemption(e: &Expr, t: &Table, ns: &str) -> Option<Result<Vec<Condition>, Reject>> {
    let (c, v) = match e {
        Expr::Cmp(Opd::Col(c), "=", Opd::Lit(v)) | Expr::Cmp(Opd::Lit(v), "=", Opd::Col(c)) if *v != Value::Null => {
            (c, Some(v))
        }
        Expr::IsNull(Opd::Col(c), false) => (c, None),
        _ => return None,
    };
    let Some(column) = t.columns.get(c) else {
        return Some(Err((RejectionClass::UnknownColumn, format!("{ns} has no column {c}"))));
    };
    Some(Ok(match v {
        Some(v) => {
            let mut out = vec![Condition { column: c.clone(), equals: coerce(column, v.clone()) }];
            if column.nullable {
                out.push(Condition { column: c.clone(), equals: Value::Null });
            }
            out
        }
        None => vec![Condition { column: c.clone(), equals: Value::Null }],
    }))
}

/// Compile a CHECK expression into rule bodies with exemptions.
fn compile_check(e: &Expr, ns: &str, t: &Table) -> Vec<Result<Core, Reject>> {
    let mut out = vec![];
    for conj in flatten_and(e) {
        let ds = flatten_or(conj);
        if ds.len() == 1 {
            match core(ds[0], ns, t) {
                Ok(v) => out.extend(v.into_iter().map(Ok)),
                Err(e) => out.push(Err(e)),
            }
            continue;
        }
        // Equalities of one column with literals: a domain.
        let same_col: Option<(&String, Vec<Opd>)> = ds
            .iter()
            .try_fold(None::<(&String, Vec<Opd>)>, |acc, d| match d {
                Expr::Cmp(Opd::Col(c), "=", Opd::Lit(v)) | Expr::Cmp(Opd::Lit(v), "=", Opd::Col(c))
                    if *v != Value::Null =>
                {
                    match acc {
                        None => Some(Some((c, vec![Opd::Lit(v.clone())]))),
                        Some((c0, mut xs)) if c0 == c => {
                            xs.push(Opd::Lit(v.clone()));
                            Some(Some((c0, xs)))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .flatten();
        if let Some((c, items)) = same_col {
            match core(&Expr::In(Opd::Col(c.clone()), items, false), ns, t) {
                Ok(v) => out.extend(v.into_iter().map(Ok)),
                Err(e) => out.push(Err(e)),
            }
            continue;
        }
        let mut unless = vec![];
        let mut cores = vec![];
        let mut failed = None;
        for d in &ds {
            match exemption(d, t, ns) {
                Some(Ok(c)) => unless.extend(c),
                Some(Err(e)) => failed = Some(e),
                None => cores.push(*d),
            }
        }
        if let Some(e) = failed {
            out.push(Err(e));
            continue;
        }
        if cores.len() != 1 {
            out.push(Err((
                RejectionClass::UnsupportedSemantics,
                "a disjunction of several constraints (only col = value / col IS NULL exemptions are expressible)"
                    .into(),
            )));
            continue;
        }
        // e OR (p AND q) = (e OR p) AND (e OR q).
        for part in flatten_and(cores[0]) {
            match core(part, ns, t) {
                Ok(v) => out.extend(v.into_iter().map(|(b, mut u)| {
                    u.extend(unless.iter().cloned());
                    Ok((b, u))
                })),
                Err(e) => out.push(Err(e)),
            }
        }
    }
    out
}

// ------------------------------------------------------------ schema model

#[derive(Debug, Clone)]
enum Kind {
    NotNull(String),
    Unique(Vec<String>),
    Primary(Vec<String>),
    Reference(Vec<String>, String, Option<Vec<String>>),
    Check(Expr),
    /// The column's declared enum type.
    EnumType(String),
    Unsupported(String),
}

#[derive(Debug, Clone)]
struct Constraint {
    table: String,
    name: Option<String>,
    kind: Kind,
    line: u32,
    excerpt: String,
}

impl Constraint {
    fn mentions(&self, col: &str) -> bool {
        let e = &self.excerpt;
        match &self.kind {
            Kind::NotNull(c) | Kind::EnumType(c) => c == col,
            Kind::Unique(cs) | Kind::Primary(cs) | Kind::Reference(cs, ..) => cs.iter().any(|c| c == col),
            Kind::Check(_) | Kind::Unsupported(_) => {
                e.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).any(|w| w.eq_ignore_ascii_case(col))
            }
        }
    }
}

#[derive(Default)]
struct Model {
    enums: BTreeMap<String, Vec<String>>,
    tables: BTreeMap<String, Table>,
    constraints: Vec<(String, Constraint)>,
    seed: BTreeMap<String, Seed>,
    notes: Vec<String>,
}

const COLUMN_KWS: &[&str] = &[
    "not",
    "null",
    "default",
    "primary",
    "unique",
    "references",
    "check",
    "constraint",
    "generated",
    "collate",
    "deferrable",
    "initially",
    "on",
];

fn col_type(words: &[String], enums: &BTreeMap<String, Vec<String>>) -> (ColType, bool) {
    let w: Vec<String> = words.iter().map(|x| x.to_ascii_lowercase()).collect();
    let first = w.first().map(String::as_str).unwrap_or("");
    let serial = matches!(first, "serial" | "bigserial" | "smallserial" | "serial4" | "serial8" | "serial2");
    let ty = match first {
        "int" | "integer" | "int2" | "int4" | "int8" | "bigint" | "smallint" | "tinyint" | "mediumint" => {
            ColType::Integer
        }
        _ if serial => ColType::Integer,
        "numeric" | "decimal" | "money" => ColType::Decimal,
        "real" | "float" | "float4" | "float8" | "double" => ColType::Float,
        "text" | "varchar" | "char" | "character" | "citext" | "uuid" | "nvarchar" | "string" | "bpchar" => {
            ColType::Text
        }
        "boolean" | "bool" => ColType::Bool,
        other => match enums.get(other) {
            Some(labels) => ColType::Enum(other.to_string(), labels.clone()),
            None => ColType::Other(w.join(" ")),
        },
    };
    (ty, serial)
}

impl Model {
    fn excerpt(text: &str, t: &[T]) -> String {
        match (t.first(), t.last()) {
            (Some(a), Some(b)) => text[a.start..b.end].split_whitespace().collect::<Vec<_>>().join(" "),
            _ => String::new(),
        }
    }

    fn add(&mut self, path: &str, c: Constraint) {
        self.constraints.push((path.to_string(), c));
    }

    fn seed_mut(&mut self, table: &str) -> &mut Seed {
        self.seed.entry(table.to_string()).or_insert_with(|| Seed { rows: vec![], complete: true })
    }

    /// A table constraint element (after an optional CONSTRAINT name).
    fn table_constraint(&mut self, path: &str, text: &str, table: &str, name: Option<String>, el: &[T]) -> bool {
        let mut p = P::new(el);
        let line = el.first().map_or(0, |t| t.line);
        let excerpt = Self::excerpt(text, el);
        let kind = if p.eat_kws(&["primary", "key"]) {
            p.name_list().map(Kind::Primary)
        } else if p.eat_kw("unique") {
            if p.eat_kws(&["nulls", "not", "distinct"]) {
                Some(Kind::Unsupported(
                    "UNIQUE NULLS NOT DISTINCT treats nulls as equal; unique_key keeps SQL's distinct nulls".into(),
                ))
            } else {
                p.eat_kws(&["nulls", "distinct"]);
                p.name_list().map(Kind::Unique)
            }
        } else if p.eat_kws(&["foreign", "key"]) {
            let cols = p.name_list();
            if p.eat_kw("references") {
                let target = p.name();
                let tcols = if p.is_sym("(") { p.name_list() } else { None };
                match (cols, target) {
                    (Some(c), Some(t)) => Some(Kind::Reference(c, t, tcols)),
                    _ => None,
                }
            } else {
                None
            }
        } else if p.eat_kw("check") {
            p.group().map(|g| Kind::Check(parse_expr(g)))
        } else if p.eat_kw("exclude") {
            Some(Kind::Unsupported("an exclusion constraint has no rule family".into()))
        } else {
            return false;
        };
        let kind = kind.unwrap_or_else(|| Kind::Unsupported("constraint not read".into()));
        self.add(path, Constraint { table: table.into(), name, kind, line, excerpt });
        true
    }

    fn column_def(&mut self, path: &str, text: &str, table: &str, el: &[T]) {
        let mut p = P::new(el);
        let Some(name) = p.ident() else { return };
        let mut words = vec![];
        while let Some(tok) = p.peek() {
            match tok {
                Tok::Word(w) if COLUMN_KWS.iter().any(|k| w.eq_ignore_ascii_case(k)) => break,
                Tok::Word(w) | Tok::Quoted(w) => {
                    words.push(w.clone());
                    p.i += 1;
                }
                Tok::Sym("(") => {
                    p.group();
                }
                Tok::Sym("[") | Tok::Sym("]") | Tok::Sym(".") => p.i += 1,
                _ => break,
            }
        }
        // A schema-qualified type name keeps its last part.
        let words: Vec<String> = match words.last() {
            Some(l) if words.len() > 1 && self.enums.contains_key(&l.to_ascii_lowercase()) => vec![l.clone()],
            _ => words,
        };
        let (ty, serial) = col_type(&words, &self.enums);
        let mut column =
            Column { ty: ty.clone(), nullable: true, default: if serial { Value::Absent } else { Value::Null } };
        if serial {
            column.nullable = false;
        }
        let line = el.first().map_or(0, |t| t.line);
        if let ColType::Enum(..) = ty {
            let excerpt = Self::excerpt(text, &el[..p.i.min(el.len())]);
            self.add(
                path,
                Constraint { table: table.into(), name: None, kind: Kind::EnumType(name.clone()), line, excerpt },
            );
        }
        let mut cname = None;
        while !p.at_end() {
            let at = p.i;
            let line = el[at].line;
            if p.eat_kw("constraint") {
                cname = p.ident();
                continue;
            }
            let (kind, span_end) = if p.eat_kws(&["not", "null"]) {
                column.nullable = false;
                (Some(Kind::NotNull(name.clone())), p.i)
            } else if p.eat_kw("null") {
                (None, p.i)
            } else if p.eat_kw("default") {
                column.default = match p.operand() {
                    Opd::Lit(v) => coerce(&column, v),
                    _ => Value::Absent,
                };
                // The rest of a default expression.
                while !p.at_end()
                    && !matches!(p.peek(), Some(Tok::Word(w)) if COLUMN_KWS.iter().any(|k| w.eq_ignore_ascii_case(k)))
                {
                    if p.is_sym("(") {
                        p.group();
                    } else {
                        p.i += 1;
                    }
                    column.default = Value::Absent;
                }
                (None, p.i)
            } else if p.eat_kws(&["primary", "key"]) {
                column.nullable = false;
                (Some(Kind::Primary(vec![name.clone()])), p.i)
            } else if p.eat_kw("unique") {
                (Some(Kind::Unique(vec![name.clone()])), p.i)
            } else if p.eat_kw("references") {
                let target = p.name().unwrap_or_default();
                let tcols = if p.is_sym("(") { p.name_list() } else { None };
                (Some(Kind::Reference(vec![name.clone()], target, tcols)), p.i)
            } else if p.eat_kw("check") {
                (p.group().map(|g| Kind::Check(parse_expr(g))), p.i)
            } else if p.eat_kw("generated") {
                column.default = Value::Absent;
                while !p.at_end() && !p.is_kw("constraint") {
                    if p.is_sym("(") {
                        p.group();
                    } else {
                        p.i += 1;
                    }
                }
                (None, p.i)
            } else {
                p.i += 1;
                (None, p.i)
            };
            if let Some(kind) = kind {
                let excerpt = format!("{name} ... {}", Self::excerpt(text, &el[at..span_end]));
                self.add(path, Constraint { table: table.into(), name: cname.take(), kind, line, excerpt });
            }
        }
        let t = self.tables.entry(table.into()).or_default();
        if !t.order.contains(&name) {
            t.order.push(name.clone());
        }
        t.columns.insert(name, column);
    }

    fn create_table(&mut self, path: &str, text: &str, p: &mut P) {
        p.eat_kws(&["if", "not", "exists"]);
        let Some(table) = p.name() else { return };
        let Some(inner) = p.group() else {
            self.notes.push(format!("{path}: CREATE TABLE {table} without a column list (AS/PARTITION OF) not read"));
            return;
        };
        self.tables.insert(table.clone(), Table::default());
        self.seed.insert(table.clone(), Seed { rows: vec![], complete: true });
        for el in split_commas(inner) {
            let mut q = P::new(el);
            let name = if q.eat_kw("constraint") { q.ident() } else { None };
            let rest = &el[q.i..];
            if self.table_constraint(path, text, &table, name, rest) {
                continue;
            }
            if P::new(el).is_kw("like") {
                self.notes.push(format!("{path}: {table} copies columns with LIKE; those columns are not read"));
                continue;
            }
            self.column_def(path, text, &table, el);
        }
    }

    fn alter_table(&mut self, path: &str, text: &str, p: &mut P, stmt: &[T]) {
        p.eat_kws(&["if", "exists"]);
        p.eat_kw("only");
        let Some(table) = p.name() else { return };
        if !self.tables.contains_key(&table) {
            self.notes
                .push(format!("{path}:{}: ALTER TABLE {table}: table not declared in the files read", stmt[0].line));
            return;
        }
        let rest = &stmt[p.i..];
        for action in split_commas(rest) {
            let mut q = P::new(action);
            if q.eat_kw("add") {
                if q.eat_kw("constraint") {
                    let name = q.ident();
                    let r = &action[q.i..];
                    if !self.table_constraint(path, text, &table, name, r) {
                        self.notes.push(format!("{path}:{}: {} not read", action[0].line, Self::excerpt(text, action)));
                    }
                    continue;
                }
                if self.table_constraint(path, text, &table, None, &action[q.i..]) {
                    continue;
                }
                q.eat_kw("column");
                q.eat_kws(&["if", "not", "exists"]);
                self.column_def(path, text, &table, &action[q.i..]);
            } else if q.eat_kw("drop") {
                if q.eat_kw("constraint") {
                    q.eat_kws(&["if", "exists"]);
                    let name = q.ident();
                    let before = self.constraints.len();
                    self.constraints.retain(|(_, c)| !(c.table == table && c.name.is_some() && c.name == name));
                    if self.constraints.len() == before {
                        self.notes.push(format!(
                            "{path}:{}: DROP CONSTRAINT {} matches no named constraint read; unnamed constraints are kept",
                            action[0].line,
                            name.unwrap_or_default()
                        ));
                    }
                } else {
                    q.eat_kw("column");
                    q.eat_kws(&["if", "exists"]);
                    if let Some(col) = q.ident() {
                        if let Some(t) = self.tables.get_mut(&table) {
                            t.columns.remove(&col);
                            t.order.retain(|c| c != &col);
                            t.primary.retain(|c| c != &col);
                        }
                        self.constraints.retain(|(_, c)| !(c.table == table && c.mentions(&col)));
                    }
                }
            } else if q.eat_kw("alter") {
                q.eat_kw("column");
                let Some(col) = q.ident() else { continue };
                if q.eat_kws(&["set", "not", "null"]) {
                    if let Some(c) = self.tables.get_mut(&table).and_then(|t| t.columns.get_mut(&col)) {
                        c.nullable = false;
                    }
                    let (line, excerpt) = (action[0].line, Self::excerpt(text, action));
                    self.add(
                        path,
                        Constraint { table: table.clone(), name: None, kind: Kind::NotNull(col), line, excerpt },
                    );
                } else if q.eat_kws(&["drop", "not", "null"]) {
                    if let Some(c) = self.tables.get_mut(&table).and_then(|t| t.columns.get_mut(&col)) {
                        c.nullable = true;
                    }
                    self.constraints
                        .retain(|(_, c)| !(c.table == table && matches!(&c.kind, Kind::NotNull(x) if *x == col)));
                } else if q.eat_kw("set") && q.eat_kw("default") {
                    let v = q.operand();
                    if let Some(c) = self.tables.get_mut(&table).and_then(|t| t.columns.get_mut(&col)) {
                        c.default = match v {
                            Opd::Lit(v) if q.at_end() => coerce(c, v),
                            _ => Value::Absent,
                        };
                    }
                } else {
                    self.notes.push(format!(
                        "{path}:{}: {} not read; rules on {table}.{col} may be stale",
                        action[0].line,
                        Self::excerpt(text, action)
                    ));
                }
            } else {
                self.notes.push(format!(
                    "{path}:{}: {} not read; rules on {table} may be stale",
                    action[0].line,
                    Self::excerpt(text, action)
                ));
            }
        }
    }

    fn insert(&mut self, path: &str, p: &mut P, stmt: &[T]) {
        let Some(table) = p.name() else { return };
        let Some(cols) = (if p.is_sym("(") { p.name_list() } else { self.tables.get(&table).map(|t| t.order.clone()) })
        else {
            return;
        };
        let Some(t) = self.tables.get(&table).cloned() else {
            self.notes
                .push(format!("{path}:{}: INSERT INTO {table}: table not declared in the files read", stmt[0].line));
            return;
        };
        let incomplete = |m: &mut Model, why: &str| {
            m.seed_mut(&table).complete = false;
            m.notes.push(format!("{path}:{}: seed rows of {table} not fully read ({why})", stmt[0].line));
        };
        if p.eat_kws(&["default", "values"]) {
            let row = t.columns.iter().map(|(c, col)| (c.clone(), col.default.clone())).collect();
            self.seed_mut(&table).rows.push(row);
            return;
        }
        if !p.eat_kw("values") {
            return incomplete(self, "INSERT without VALUES");
        }
        let mut rows = vec![];
        while let Some(inner) = p.group() {
            let items = split_commas(inner);
            if items.len() != cols.len() {
                return incomplete(self, "a VALUES row with a different number of columns");
            }
            let mut row: Row = t.columns.iter().map(|(c, col)| (c.clone(), col.default.clone())).collect();
            for (c, it) in cols.iter().zip(items) {
                let Some(column) = t.columns.get(c) else {
                    return incomplete(self, &format!("unknown column {c}"));
                };
                let mut q = P::new(it);
                let v = if q.eat_kw("default") && q.at_end() {
                    column.default.clone()
                } else {
                    let mut q = P::new(it);
                    match q.operand() {
                        Opd::Lit(v) if q.at_end() => coerce(column, v),
                        _ => Value::Absent,
                    }
                };
                row.insert(c.clone(), v);
            }
            rows.push(row);
            if !p.eat_sym(",") {
                break;
            }
        }
        if !p.at_end() {
            // ON CONFLICT may skip rows; RETURNING is harmless.
            if !p.is_kw("returning") {
                self.seed_mut(&table).rows.extend(rows);
                return incomplete(self, "ON CONFLICT or a trailing clause");
            }
        }
        self.seed_mut(&table).rows.extend(rows);
    }

    fn statement(&mut self, path: &str, text: &str, stmt: &[T]) {
        let mut p = P::new(stmt);
        if p.eat_kw("create") {
            p.eat_kws(&["or", "replace"]);
            for k in ["global", "local", "temporary", "temp", "unlogged"] {
                p.eat_kw(k);
            }
            if p.eat_kw("table") {
                return self.create_table(path, text, &mut p);
            }
            if p.eat_kw("type") {
                let Some(name) = p.name() else { return };
                if p.eat_kw("as") && p.eat_kw("enum") {
                    let labels = p
                        .group()
                        .map(|g| {
                            split_commas(g)
                                .into_iter()
                                .filter_map(|x| match x.first().map(|t| &t.tok) {
                                    Some(Tok::Str(s)) => Some(s.clone()),
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    self.enums.insert(name, labels);
                }
                return;
            }
            let unique = p.eat_kw("unique");
            if p.eat_kw("index") {
                if !unique {
                    return;
                }
                p.eat_kw("concurrently");
                p.eat_kws(&["if", "not", "exists"]);
                if !p.is_kw("on") {
                    p.name();
                }
                if !p.eat_kw("on") {
                    return;
                }
                p.eat_kw("only");
                let Some(table) = p.name() else { return };
                if p.eat_kw("using") {
                    p.ident();
                }
                let line = stmt[0].line;
                let excerpt = Self::excerpt(text, stmt);
                let exprs = p.is_sym("(") && {
                    let save = p.i;
                    let g = p.group().unwrap_or(&[]);
                    p.i = save;
                    split_commas(g).iter().any(|e| e.len() != 1)
                };
                let cols = p.name_list();
                let kind = if exprs {
                    Kind::Unsupported("a unique index on expressions has no rule family".into())
                } else if p.eat_kw("where") {
                    Kind::Unsupported("a partial unique index (WHERE ...) has no rule family".into())
                } else {
                    match cols {
                        Some(c) => Kind::Unique(c),
                        None => Kind::Unsupported("index columns not read".into()),
                    }
                };
                self.add(path, Constraint { table, name: None, kind, line, excerpt });
            }
            return;
        }
        if p.eat_kw("alter") && p.eat_kw("table") {
            return self.alter_table(path, text, &mut p, stmt);
        }
        let mut p = P::new(stmt);
        if p.eat_kw("drop") && p.eat_kw("table") {
            p.eat_kws(&["if", "exists"]);
            for x in split_commas(&stmt[p.i..]) {
                if let Some(t) = P::new(x).name() {
                    self.tables.remove(&t);
                    self.seed.remove(&t);
                    self.constraints.retain(|(_, c)| c.table != t);
                }
            }
            return;
        }
        let mut p = P::new(stmt);
        if p.eat_kw("insert") && p.eat_kw("into") {
            return self.insert(path, &mut p, stmt);
        }
        let mut p = P::new(stmt);
        for (kw, verb) in [("update", "UPDATE"), ("delete", "DELETE"), ("copy", "COPY"), ("truncate", "TRUNCATE")] {
            if p.eat_kw(kw) {
                p.eat_kw("from");
                p.eat_kw("table");
                p.eat_kw("only");
                if let Some(t) = p.name()
                    && self.seed.contains_key(&t)
                {
                    if verb == "TRUNCATE" {
                        self.seed.insert(t, Seed { rows: vec![], complete: true });
                    } else {
                        self.seed_mut(&t).complete = false;
                        self.notes
                            .push(format!("{path}:{}: {verb} {t}: seed rows of {t} not fully read", stmt[0].line));
                    }
                }
                return;
            }
        }
    }
}

/// Analyze the SQL files of one store (in the order they run). `enforces`
/// says whether the store enforces declared constraints itself.
pub fn analyze(service: &str, files: &[(String, String)], enforces: bool) -> (BTreeMap<String, Table>, Found) {
    let mut m = Model::default();
    for (path, text) in files {
        for stmt in statements(lex(text)) {
            m.statement(path, text, &stmt);
        }
    }
    // Primary keys (last declaration wins) and NOT NULL implied by them.
    for (_, c) in &m.constraints {
        if let (Kind::Primary(cols), Some(t)) = (&c.kind, m.tables.get_mut(&c.table)) {
            t.primary = cols.clone();
            for col in cols {
                if let Some(x) = t.columns.get_mut(col) {
                    x.nullable = false;
                }
            }
        }
    }
    let mut found = Found { notes: std::mem::take(&mut m.notes), ..Default::default() };
    for (t, s) in &m.seed {
        found.seed.insert(format!("{service}.{t}"), s.clone());
    }
    let enforced_by = enforces.then(|| service.to_string());
    for (path, c) in &m.constraints {
        let ns = format!("{service}.{}", c.table);
        let mut src = source(path, Some(c.line), "sql-ddl", RuleBasis::DeclaredConstraint, c.excerpt.clone());
        src.enforced_by = enforced_by.clone();
        let Some(t) = m.tables.get(&c.table) else {
            found.reject(
                src,
                RejectionClass::UnknownTable,
                &ns,
                format!("{} is not declared in the files read", c.table),
            );
            continue;
        };
        let push = |found: &mut Found, body: RuleBody, unless: Vec<Condition>| {
            found.proposals.push(Proposal::new(body, unless, src.clone()));
        };
        match &c.kind {
            Kind::NotNull(col) => push(&mut found, RuleBody::NotNull { ns: ns.clone(), column: col.clone() }, vec![]),
            Kind::Unique(cols) => {
                push(&mut found, RuleBody::UniqueKey { ns: ns.clone(), columns: cols.clone() }, vec![])
            }
            Kind::Primary(cols) => {
                push(&mut found, RuleBody::UniqueKey { ns: ns.clone(), columns: cols.clone() }, vec![]);
                for col in cols {
                    push(&mut found, RuleBody::NotNull { ns: ns.clone(), column: col.clone() }, vec![]);
                }
            }
            Kind::EnumType(col) => {
                if let Some(ColType::Enum(_, labels)) = t.columns.get(col).map(|x| &x.ty) {
                    let allowed = labels.iter().map(|l| Value::Str(l.clone())).collect();
                    push(&mut found, RuleBody::ValueDomain { ns: ns.clone(), column: col.clone(), allowed }, vec![]);
                }
            }
            Kind::Reference(cols, target, tcols) => {
                let tcols = match tcols {
                    Some(x) => x.clone(),
                    None => match m.tables.get(target) {
                        Some(tt) if !tt.primary.is_empty() => tt.primary.clone(),
                        Some(_) => {
                            found.reject(
                                src,
                                RejectionClass::Unbound,
                                &ns,
                                format!("{target} has no primary key to reference"),
                            );
                            continue;
                        }
                        None => {
                            found.reject(
                                src,
                                RejectionClass::UnknownTable,
                                &ns,
                                format!("referenced table {target} is not declared"),
                            );
                            continue;
                        }
                    },
                };
                push(
                    &mut found,
                    RuleBody::Reference {
                        ns: ns.clone(),
                        columns: cols.clone(),
                        target_ns: format!("{service}.{target}"),
                        target_columns: tcols,
                    },
                    vec![],
                );
            }
            Kind::Check(e) => {
                for r in compile_check(e, &ns, t) {
                    match r {
                        Ok((body, unless)) => push(&mut found, body, unless),
                        Err((class, detail)) => found.reject(src.clone(), class, &ns, detail),
                    }
                }
            }
            Kind::Unsupported(why) => found.reject(src, RejectionClass::UnsupportedSemantics, &ns, why.clone()),
        }
    }
    (m.tables, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_parse_including_dump_style_casts_and_any() {
        let t = |s: &str| parse_expr(&lex(s));
        assert_eq!(t("units >= 0"), Expr::Cmp(Opd::Col("units".into()), ">=", Opd::Lit(Value::int(0))));
        assert_eq!(t("(-2.50) <= x"), Expr::Cmp(Opd::Lit(Value::Dec("-2.50".into())), "<=", Opd::Col("x".into())));
        match t("((status)::text = ANY ((ARRAY['placed'::character varying, 'shipped'::character varying])::text[]))") {
            Expr::In(Opd::Col(c), items, false) => {
                assert_eq!(c, "status");
                assert_eq!(items, vec![Opd::Lit(Value::str("placed")), Opd::Lit(Value::str("shipped"))]);
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(t("kind = 'fee' OR amount = charged"), Expr::Or(_)));
        assert_eq!(t("lower(email) = email"), Expr::Cmp(Opd::Other, "=", Opd::Col("email".into())));
        assert_eq!(t("a + b > 0"), Expr::Cmp(Opd::Other, ">", Opd::Lit(Value::int(0))));
        assert!(matches!(t("x NOT BETWEEN 1 AND 2"), Expr::Between(_, _, _, true)));
    }

    #[test]
    fn integer_strict_bounds_are_exact_decimal_strict_bounds_are_rejected() {
        let (tables, f) = analyze(
            "db",
            &[(
                "s.sql".into(),
                "CREATE TABLE t (a integer CHECK (a > 2.5), b numeric(10,2) CHECK (b > 0), c integer CHECK (c < -1));"
                    .into(),
            )],
            true,
        );
        assert!(tables.contains_key("t"));
        let bodies: Vec<&RuleBody> = f.proposals.iter().map(|p| &p.body).collect();
        assert!(bodies.contains(&&RuleBody::NumericBound {
            ns: "db.t".into(),
            column: "a".into(),
            min: Some(Value::int(3)),
            max: None
        }));
        assert!(bodies.contains(&&RuleBody::NumericBound {
            ns: "db.t".into(),
            column: "c".into(),
            min: None,
            max: Some(Value::int(-2))
        }));
        assert_eq!(f.rejections.len(), 1);
        assert_eq!(f.rejections[0].class, RejectionClass::UnsupportedSemantics);
        assert_eq!(f.rejections[0].source.span.line, Some(1));
    }
}
