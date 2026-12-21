//! Existing executable tests (R2 discovery targets) -> workload nodes. A
//! test command is run as a process node with an unknown expectation; its
//! exit status is its own assertion. A project without tests yields no
//! nodes and a fact saying so: generation from schemas or routes is then
//! the path (Q15).

use super::*;

pub fn import(graph: &ProjectGraph) -> (Vec<WorkloadRecipe>, Vec<Fact>) {
    let mut out = vec![];
    let mut facts = vec![];
    for t in graph.targets.iter().filter(|t| t.kind == TargetKind::Test) {
        let rid = format!("test.{}", t.id);
        let Ok(gid) = id(&rid) else { continue };
        let mut n = new_node("run", "tests", Boundary::Process, &format!("host:{}", t.command.join(" ")));
        n.source = Some(WorkloadSource::ExistingTest);
        n.stage = Stage::Assertion;
        n.expect = Some(Expectation::Unknown);
        n.inputs.insert("cwd".into(), Binding::Literal { value: Value::str(&t.cwd) });
        let g = ActionGraph { id: gid, actors: vec![actor("tests", None)], slots: vec![], nodes: vec![n] };
        facts.push(fact(
            "existing_test",
            format!("{} ({})", t.command.join(" "), t.tool),
            &t.cwd,
            None,
            Confidence::Certain,
        ));
        out.push(recipe(&rid, g, vec![WorkloadSource::ExistingTest], vec![], BTreeMap::new(), vec![]));
    }
    if out.is_empty() {
        facts.push(fact(
            "no_tests",
            "no test targets discovered; workloads come from schemas, routes, tasks or sessions",
            ".",
            None,
            Confidence::Certain,
        ));
    }
    (out, facts)
}
