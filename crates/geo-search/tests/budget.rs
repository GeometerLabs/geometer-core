//! The permit budget and the depth bound agree (A18): the depth bound counts choices, so a trial of an agent that
//! makes many lookups (steps with one way to go) takes many more steps than choices. The permit budget a campaign
//! gets for its trials must cover that, or the search stops on permits before it has used its trials.

mod support;

use geo_contracts::*;
use geo_reference::model::{Expr, Instr, Model};
use geo_search::{Config, Dependence, End, Explorer, permits_for};
use support::*;

/// An agent that looks things up twelve times, then starts a helper; the two then write in either order.
fn lookup_heavy() -> Model {
    let mut agent: Vec<Instr> = (0..12).map(|_| Instr::Read { var: "x", into: "l" }).collect();
    agent.push(Instr::Spawn {
        program: vec![Instr::Write { var: "y", value: Expr::c(1) }, Instr::Write { var: "y", value: Expr::c(2) }],
    });
    agent.push(Instr::Write { var: "y", value: Expr::c(3) });
    agent.push(Instr::Write { var: "y", value: Expr::c(4) });
    Model { initial: [("x", 0), ("y", 0)].into_iter().collect(), actors: vec![agent] }
}

#[test]
fn a_lookup_heavy_agent_uses_its_trials_before_the_permit_budget_runs_out() {
    let (trials, depth) = (8u64, 4u32);
    let mut x = Explorer::new(Config {
        campaign: id("lookups"),
        strategy: SearchStrategy::Exhaustive,
        seed: 1,
        budget: SearchBudget { trials, permits: permits_for(trials, depth), depth },
        dependence: Dependence::new(vec![]),
    })
    .unwrap();
    let mut a = ModelAdapter::new(lookup_heavy(), Fault::None, None);
    let mut complete = 0;
    while let Some(t) = x.next_trial(&mut a) {
        assert!(t.end != End::Complete || t.schedule.len() > 12, "the lookups come first: {} steps", t.schedule.len());
        if t.end == End::Complete {
            complete += 1;
        }
    }
    let r = x.reach();
    assert_ne!(r.exhausted.as_deref(), Some("permits"), "stopped on permits after {complete} trial(s): {r:?}");
    assert!(r.finished && complete == 6, "every order of the four writes is tried: {complete} complete, {r:?}");
}
