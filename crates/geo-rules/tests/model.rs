//! Model proposals (plan R8b), the pure half, with scripted model answers:
//! the prompt is bounded and deterministic, a cited and well-typed proposal
//! becomes an ordinary candidate (basis model_proposal, intent
//! candidate_rule), and everything else is a counted rejection or an
//! invalid answer: unknown names, type mismatches, unsupported families,
//! uncited proposals and citations to lines never shown. A model proposal
//! with the same meaning as a declared constraint merges into one candidate
//! and is not model-only yield.

use geo_contracts::*;
use geo_rules::propose::model::{self, Excerpt};
use geo_rules::propose::{self, Catalog, Store, sql};

const SCHEMA: &str = "CREATE TABLE coupons (code TEXT PRIMARY KEY, used BOOLEAN NOT NULL DEFAULT false);\n\
                      CREATE TABLE redemptions (id SERIAL PRIMARY KEY, code TEXT NOT NULL, amount_cents INTEGER);\n";

fn catalog() -> (Catalog, propose::Found) {
    let (tables, found) = sql::analyze("db", &[("db/schema.sql".into(), SCHEMA.into())], true);
    let mut cat = Catalog::default();
    cat.stores.insert("db".into(), Store { engine: "postgres".into(), state: true, history: true, tables });
    (cat, found)
}

fn excerpts() -> Vec<Excerpt> {
    vec![
        Excerpt {
            path: "test/redeem.test.ts".into(),
            kind: "test".into(),
            text: "it('redeems a coupon once', async () => {\n  await redeem('SAVE10');\n  await expect(redeem('SAVE10')).rejects.toThrow('already redeemed');\n});\n".into(),
        },
        Excerpt { path: "db/schema.sql".into(), kind: "schema".into(), text: SCHEMA.into() },
    ]
}

const ANALYZER: &str = "model:scripted/fixture";

fn answer(items: &str) -> String {
    format!("```json\n{{\"proposals\": [{items}]}}\n```")
}

#[test]
fn a_cited_well_typed_proposal_is_an_ordinary_candidate() {
    let (cat, mut found) = catalog();
    let text = answer(
        r#"{"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
            "citations": [{"path": "test/redeem.test.ts", "start_line": 3, "end_line": 3}],
            "rationale": "a second redemption of one code is rejected"}"#,
    );
    let parsed = model::parse(&text, &excerpts(), ANALYZER);
    assert!(parsed.invalid_output.is_none());
    assert_eq!((parsed.read, parsed.found.proposals.len()), (1, 1));
    found.extend(parsed.found);
    let p = propose::compile(found, &cat);
    let c = p.candidates.iter().find(|c| c.rule.id.as_str() == "candidate.db.redemptions.unique.code").unwrap();
    assert!(model::model_only(c));
    assert_eq!(c.rule.intent, IntentLevel::CandidateRule);
    let s = &c.sources[0];
    assert_eq!(
        (s.basis, s.analyzer.as_str(), s.span.path.as_str(), s.span.line),
        (RuleBasis::ModelProposal, ANALYZER, "test/redeem.test.ts", Some(3))
    );
    assert!(s.excerpt.contains("already redeemed") && s.excerpt.contains("model rationale"));
    // Bindings are the same as for any state rule on that table.
    assert!(c.bindings.iter().any(|b| b.mode == RuleMode::Explore && matches!(b.support, BindingSupport::Supported)));
}

#[test]
fn invalid_proposals_are_counted_never_approximated() {
    let (cat, mut found) = catalog();
    let cite = r#""citations": [{"path": "test/redeem.test.ts", "start_line": 1, "end_line": 2}]"#;
    let text = answer(&[
        // Unknown column (the pipeline's validation rejects it).
        format!(r#"{{"family": "not_null", "table": "db.redemptions", "column": "coupon_code", {cite}}}"#),
        // A bound on a text column.
        format!(r#"{{"family": "numeric_bound", "table": "db.coupons", "column": "code", "min": 1, "max": null, {cite}}}"#),
        // A family the pipeline does not check.
        format!(r#"{{"family": "terminal_after", "table": "db.coupons", {cite}}}"#),
        // Uncited, and cited to a line never shown.
        r#"{"family": "not_null", "table": "db.redemptions", "column": "amount_cents"}"#.to_string(),
        r#"{"family": "not_null", "table": "db.redemptions", "column": "amount_cents", "citations": [{"path": "test/redeem.test.ts", "start_line": 40, "end_line": 41}]}"#.to_string(),
        // A value that is not a scalar.
        format!(r#"{{"family": "value_domain", "table": "db.coupons", "column": "used", "allowed": [{{"x": 1}}], {cite}}}"#),
    ]
    .join(","));
    let parsed = model::parse(&text, &excerpts(), ANALYZER);
    assert_eq!(parsed.read, 6);
    found.extend(parsed.found);
    let p = propose::compile(found, &cat);
    let classes: Vec<(&str, &str)> = p
        .rejections
        .iter()
        .filter(|r| r.source.basis == RuleBasis::ModelProposal)
        .map(|r| (r.class.as_str(), r.subject.as_str()))
        .collect();
    assert!(classes.contains(&("unknown_column", "db.redemptions.coupon_code is not null")), "{classes:?}");
    assert!(classes.iter().any(|(c, s)| *c == "type_mismatch" && s.contains("db.coupons.code")), "{classes:?}");
    assert!(classes.contains(&("unsupported_semantics", "terminal_after")), "{classes:?}");
    assert_eq!(classes.iter().filter(|(c, _)| *c == "unbound").count(), 2, "{classes:?}");
    assert!(classes.contains(&("type_mismatch", "value_domain")), "{classes:?}");
    assert!(p.candidates.iter().all(|c| !model::model_only(c)), "no model candidate survives");
}

#[test]
fn unreadable_answers_are_invalid_output() {
    for bad in ["I think coupons should be unique.", "{\"rules\": []}", "{\"proposals\": ["] {
        let parsed = model::parse(bad, &excerpts(), ANALYZER);
        assert!(parsed.invalid_output.is_some(), "{bad}");
        assert!(parsed.found.proposals.is_empty() && parsed.found.rejections.is_empty());
    }
    assert!(model::parse("{\"proposals\": []}", &excerpts(), ANALYZER).invalid_output.is_none());
}

#[test]
fn a_restated_constraint_merges_and_is_not_model_yield() {
    let (cat, mut found) = catalog();
    let text = answer(
        r#"{"family": "not_null", "table": "db.redemptions", "column": "code",
            "citations": [{"path": "db/schema.sql", "start_line": 2, "end_line": 2}]}"#,
    );
    found.extend(model::parse(&text, &excerpts(), ANALYZER).found);
    let p = propose::compile(found, &cat);
    let c = p.candidates.iter().find(|c| c.rule.id.as_str() == "candidate.db.redemptions.code.not-null").unwrap();
    assert_eq!(c.sources.len(), 2);
    // The declared constraint ranks first; the model source is kept beside it.
    assert_eq!((c.sources[0].basis, c.sources[1].basis), (RuleBasis::DeclaredConstraint, RuleBasis::ModelProposal));
    assert!(!model::model_only(c));
}

#[test]
fn the_prompt_is_bounded_and_deterministic() {
    let (cat, found) = catalog();
    let known: Vec<String> =
        propose::compile(found, &cat).candidates.iter().map(|c| propose::describe(&c.rule.meaning.body)).collect();
    let files = vec![
        ("src/coupons.ts".to_string(), "code".to_string(), "export async function redeem(code) {\n".repeat(200)),
        ("db/schema.sql".to_string(), "schema".to_string(), SCHEMA.to_string()),
        ("test/redeem.test.ts".to_string(), "test".to_string(), excerpts()[0].text.clone()),
    ];
    let (ex, notes) = model::select(files.clone(), 10, 2000, 3000);
    assert_eq!(
        ex.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        ["test/redeem.test.ts", "src/coupons.ts", "db/schema.sql"]
    );
    assert!(ex[1].text.len() <= 2000 && notes.iter().any(|n| n.starts_with("src/coupons.ts: cut to")), "{notes:?}");
    let (s1, u1) = model::prompt(&cat, &known, &ex);
    let (s2, u2) = model::prompt(&cat, &known, &model::select(files, 10, 2000, 3000).0);
    assert_eq!((s1.as_str(), u1.as_str()), (s2.as_str(), u2.as_str()));
    assert!(
        u1.contains("table db.redemptions: id integer not null primary key, code text not null, amount_cents integer"),
        "{u1}"
    );
    assert!(u1.contains("db.redemptions.code is not null"), "known candidates are listed");
    assert!(u1.contains("   3|   await expect(redeem('SAVE10')).rejects.toThrow('already redeemed');"));
    assert!(s1.contains("\"family\": \"unique_key\"") && s1.contains("JSON only"));
    // Table names are given with their service prefix; only bindable families are offered.
    assert!(u1.contains("NAMES tables: db.coupons, db.redemptions"), "{u1}");
    assert!(!s1.contains("at_most_once_effect"), "no tool operations declared");
}
