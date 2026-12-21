//! Host-managed environments (`geo env ...`): plan, provision, reset and
//! tear down, with state persisted in the host store so an environment
//! outlives the command that created it and `geo gc` can tell owned from
//! orphaned resources.

use crate::home::Home;
use anyhow::{Context, Result, bail};
use geo_contracts::*;
use geo_env::runtime::{Env, EnvOptions, ResetControl};
use std::path::Path;

pub const NS: &str = "environments";
pub const SESSION_OWNER: &str = "env-session";

fn opts(home: &Home) -> EnvOptions {
    let mut o = EnvOptions::new(&home.host_id, SESSION_OWNER);
    o.pull_ledger = Some(home.pull_ledger());
    o.secret_vault = Some(home.secret_vault());
    o.tls_dir = Some(home.tls_dir()); // R11: the per-environment test CA lives in the home
    o
}

/// [`geo_env::plan::plan_with_declarations`] for a plan that is going to be run or inferred from. An agent service the
/// project's Compose file builds from its own image gets the model clients' standard settings, pointed at the
/// stand-in, as an agent in a Dockerfile-only project already does (the Compose file names only the settings its
/// author wrote; an SDK that reads its own variable, such as `GOOGLE_GEMINI_BASE_URL`, would reach the real provider).
/// A setting the project has wins.
pub fn plan_for_runs(root: &Path, graph: &ProjectGraph, declarations: Option<&Path>) -> Result<geo_env::plan::Planned> {
    let mut p = geo_env::plan::plan_with_declarations(root, graph, declarations)?;
    point_agents_at_the_stand_in(&root.canonicalize()?, &mut p.spec);
    Ok(p)
}

/// The Compose half of [`plan_for_runs`]: other plans (no Compose file) get the same settings from the agent service
/// inference makes up.
pub fn point_agents_at_the_stand_in(root: &Path, spec: &mut EnvironmentSpec) {
    if !spec.source.as_str().starts_with("compose:") {
        return;
    }
    for s in spec.services.iter_mut().filter(|s| s.kind == ServiceKind::Application && s.build_context.is_some()) {
        let svc = geo_infer::Svc {
            id: s.id.to_string(),
            application: true,
            context: s.build_context.clone(),
            ..Default::default()
        };
        if geo_infer::tasks::is_agent(root, &svc, &Default::default()) {
            geo_infer::compose::point_model_clients_at_the_stand_in(&mut s.env);
        }
    }
}

pub fn plan(root: &Path) -> Result<EnvironmentSpec> {
    plan_with(root, None)
}

/// [`plan`] with declarations kept outside the project (see [`crate::decl`]).
pub fn plan_with(root: &Path, declarations: Option<&Path>) -> Result<EnvironmentSpec> {
    let root = root.canonicalize()?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    Ok(plan_for_runs(&root, &graph, declarations)?.spec)
}

pub fn up(home: &Home, root: &Path, log: &dyn Fn(&str)) -> Result<Env> {
    let root = root.canonicalize()?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let planned = geo_env::plan::plan_with_secrets(&root, &graph)?;
    let files = geo_discover::snapshot_files(&root)?;
    let mut o = opts(home);
    o.secrets = planned.secrets;
    let env = Env::provision(&root, &files, planned.spec, o, log)?;
    save(home, &env)?;
    home.store.event(None, "environment_up", &env.state.instance)?;
    Ok(env)
}

pub fn save(home: &Home, env: &Env) -> Result<()> {
    home.store.put_kv(NS, &env.state.instance, &env.save()?)?;
    Ok(())
}

pub fn load(home: &Home, instance: &str) -> Result<Env> {
    let b = home.store.get_kv(NS, instance)?.with_context(|| format!("no environment {instance}"))?;
    Env::load(&b, opts(home))
}

pub fn list(home: &Home) -> Result<Vec<Env>> {
    home.store.list_kv(NS)?.iter().map(|(_, b)| Env::load(b, opts(home))).collect()
}

pub fn reset(home: &Home, instance: &str, log: &dyn Fn(&str)) -> Result<ResetReceipt> {
    let mut env = load(home, instance)?;
    let r = env.reset(&ResetControl::default(), log)?;
    save(home, &env)?;
    let d = home.store.publish(&r.encode(), "reset_receipt")?;
    home.store.attach(&format!("environment:{instance}"), &format!("receipt:{}", r.generation), &d)?;
    Ok(r)
}

pub fn down(home: &Home, instance: &str) -> Result<Vec<String>> {
    let mut env = load(home, instance)?;
    let problems = env.teardown(true);
    if problems.is_empty() {
        home.store.delete_kv(NS, instance)?;
        home.store.event(None, "environment_down", instance)?;
    } else {
        bail!("teardown incomplete (record kept for retry): {}", problems.join("; "));
    }
    Ok(problems)
}

/// Instances of `geo env up` sessions that are recorded as live.
pub fn live_instances(home: &Home) -> Result<Vec<String>> {
    Ok(home.store.list_kv(NS)?.into_iter().map(|(k, _)| k).collect())
}
