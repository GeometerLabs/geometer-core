//! Generated shrink cases: two or three principals (each with a login that
//! is declared setup or an ordinary action), an order, two refunds of it by
//! random principals (sometimes a retry of the first) and one to four noise
//! nodes (browsing, notes with literal text and a parameter, deposits with
//! literal or boundary-generated amounts). A seeded random search finds a
//! schedule where the racy check-then-act refund pays twice; the witness
//! forces that whole schedule.

use super::*;

pub struct Case {
    pub seed: u64,
    pub app: App,
    pub rules: Vec<RefRule>,
    pub target: Obligation,
    pub witness: Witness,
}

pub fn workload(seed: u64) -> WorkloadRecipe {
    let mut r = Rng(seed ^ 0x5eed_cafe);
    let principals = ["alice", "bob", "carol"];
    let k = 2 + r.below(2);
    let actors = &principals[..k];
    let mut nodes = vec![];
    for a in actors {
        let login = node(&format!("login-{a}"), a, "login", &[]);
        nodes.push(if r.below(2) == 0 { setup(login) } else { login });
    }
    let order = input(
        node("order-1", "alice", "create_order", &["login-alice"]),
        "body.customer",
        Binding::Slot { slot: id("customer") },
    );
    nodes.push(order);
    for (i, x) in ["a", "b"].iter().enumerate() {
        let who = actors[r.below(k)];
        let pick = ["at", "below", "above"][r.below(3)];
        let mut n = consumes(node(&format!("refund-{x}"), who, "refund", &[]), "order-1");
        n = input(
            n,
            "body.amount",
            generated("decimal_boundary", &[("threshold", Value::Dec("50.00".into())), ("pick", Value::str(pick))]),
        );
        n.expect = Some(Expectation::Write);
        if i == 1 && r.below(2) == 0 {
            n.retry_of = Some(id("refund-a"));
        }
        nodes.push(n);
    }
    for j in 0..1 + r.below(4) {
        let who = actors[r.below(k)];
        let earlier: Vec<String> = nodes
            .iter()
            .filter(|n| n.actor.as_str() == who && n.id.as_str().starts_with("noise-"))
            .map(|n| n.id.to_string())
            .collect();
        let after = if !earlier.is_empty() && r.below(2) == 0 {
            earlier[r.below(earlier.len())].clone()
        } else {
            format!("login-{who}")
        };
        let nid = format!("noise-{j}");
        let n = match r.below(3) {
            0 => node(&nid, who, "browse", &[&after]),
            1 => {
                let text: String = "lorem ipsum dolor sit amet".chars().take(5 + r.below(20)).collect();
                let n = input(node(&nid, who, "note", &[&after]), "body.text", lit(Value::str(text)));
                if r.below(2) == 0 { input(n, "body.greeting", Binding::Slot { slot: id("greeting") }) } else { n }
            }
            _ => {
                let amount = if r.below(2) == 0 {
                    lit(Value::int(1 + r.below(500) as i128))
                } else {
                    let pick = ["min", "above_min", "below_max", "max"][r.below(4)];
                    generated(
                        "int_boundary",
                        &[("min", Value::int(1)), ("max", Value::int(500)), ("pick", Value::str(pick))],
                    )
                };
                input(node(&nid, who, "deposit", &[&after]), "body.amount", amount)
            }
        };
        nodes.push(n);
    }
    recipe(nodes)
}

pub fn case(seed: u64) -> Option<Case> {
    let rules = vec![refund_once(), balance_nonnegative()];
    let target = Obligation::of(&rules[0].rule);
    let app = App::default();
    let witness = find_violation(app, &rules, &workload(seed), &target, seed, 300)?;
    Some(Case { seed, app, rules, target, witness })
}
