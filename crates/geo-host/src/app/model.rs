//! The model setting as the workspace and the CLI use it (R18, ADR-0031): the status view, changing
//! the setting, the first-run question, "Suggest more rules with a model", and the candidate a
//! model-change check takes from the `check` scope.
//!
//! Nothing here runs unless a person (or CI, by environment) asked: `geo ci`, Explore and rule
//! review never reach this module, so with no model chosen nothing calls one (R13).

use super::*;
use crate::local_model::{self, LocalConfig};
use crate::model_setting::{self as ms, Choice, Hosted, Scope, SetOutcome, SetRequest};

type EnvFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// What every model operation needs: where the home is, how to find Ollama, where keys and
/// consent live, and how to read the environment (injectable so tests do not touch the real one).
#[derive(Clone)]
pub struct ModelCtx {
    pub home_dir: PathBuf,
    pub local: LocalConfig,
    pub hosted: Arc<dyn Hosted>,
    pub env: Arc<EnvFn>,
}

impl ModelCtx {
    /// The real machine and process environment.
    pub fn from_process(home_dir: &Path) -> ModelCtx {
        ModelCtx {
            home_dir: home_dir.to_path_buf(),
            local: LocalConfig::from_env(),
            hosted: ms::default_hosted(home_dir),
            env: Arc::new(|n| std::env::var(n).ok()),
        }
    }
    fn env(&self) -> impl Fn(&str) -> Option<String> + '_ {
        move |n| (self.env)(n)
    }
    fn local_ready(&self) -> impl Fn(&str) -> Result<(), String> + '_ {
        move |model| {
            if geo_models::cloud_name(model) {
                return Err(format!("{model} is a cloud model and is refused."));
            }
            if local_model::model_on_disk(&self.local, &self.home_dir, model) {
                return Ok(());
            }
            // A running server may hold it in a store this process cannot see.
            if local_model::running(&self.local).is_some_and(|_| {
                local_model::listed_models(&self.local.endpoint).is_ok_and(|v| v.iter().any(|n| n == model))
            }) {
                return Ok(());
            }
            Err(format!(
                "{model} is not on this computer yet. Get it in Model settings (or run `geo model setup-local`)."
            ))
        }
    }
}

/// The whole picture for the Model screen and `geo model`.
pub fn status(ctx: &ModelCtx) -> Result<J> {
    let env = ctx.env();
    let ready = ctx.local_ready();
    let mut scopes = serde_json::Map::new();
    for s in Scope::ALL {
        scopes.insert(s.as_str().into(), ms::scope_view(&ctx.home_dir, s, &*ctx.hosted, &env, &ready)?);
    }
    let local_model_name = Scope::ALL
        .iter()
        .find_map(|s| match ms::resolve(&ctx.home_dir, *s, &env).ok()?.choice {
            Choice::Local { model } => Some(model),
            _ => None,
        })
        .unwrap_or_else(|| ms::DEFAULT_LOCAL_MODEL.to_string());
    let gateway = ms::gateway_url(&env);
    let stored = ms::load(&ctx.home_dir)?;
    Ok(json!({
        "scopes": scopes,
        "local": local_model::status_view(&ctx.local, &ctx.home_dir, &local_model_name),
        "geometer": {
            "available": gateway.is_some(),
            "reason": if gateway.is_some() { J::Null } else { json!("Geometer models are not available yet.") },
        },
        // The first-run question is asked once, before any model has been chosen or declined.
        "ask_first_run": stored.proposals.asked == ms::Asked::Never && stored.proposals.choice == Choice::None
            && ms::resolve(&ctx.home_dir, Scope::Proposals, &env)?.source == ms::Source::Default,
        "notice": ms::consent_notice("the provider you choose"),
        "default_local_model": ms::DEFAULT_LOCAL_MODEL,
    }))
}

/// Change the setting. `NeedsConsent` is returned, not raised: the workspace shows the notice and
/// asks again with `consent: true`.
pub fn set_setting(ctx: &ModelCtx, req: &SetRequest) -> Result<SetOutcome> {
    ms::set(&ctx.home_dir, &*ctx.hosted, &ctx.env(), req)
}

/// A usable backend for a scope: its provider spec, endpoint, limit and, for a local model, the
/// server (kept alive while the handle lives). Never downloads anything.
pub struct Prepared {
    pub choice: Choice,
    pub spec: String,
    pub endpoint: Option<String>,
    pub limit: ms::Limit,
    pub source: ms::Source,
    /// Hosted settings for the provider boundary (the gateway address, from the environment).
    pub hosted: geo_models::Hosted,
    _handle: Option<local_model::Handle>,
}

impl Prepared {
    /// The provider budget: the defaults bounded by the spend limit (tokens, and money for a priced
    /// backend).
    pub fn budget(&self) -> geo_models::Budget {
        self.limit.apply(geo_models::Budget::default())
    }
}

pub fn prepare(ctx: &ModelCtx, scope: Scope) -> Result<Prepared> {
    let env = ctx.env();
    let r = ms::resolve(&ctx.home_dir, scope, &env)?;
    let ready = ctx.local_ready();
    if let Err(why) = ms::readiness(&r, &*ctx.hosted, &env, &ready) {
        bail!(why);
    }
    let spec = r.choice.backend_spec().context("No model is chosen.")?;
    let (endpoint, handle) = match &r.choice {
        Choice::Local { .. } => {
            let h = local_model::acquire(&ctx.local, &ctx.home_dir).map_err(|e| anyhow::anyhow!(e))?;
            (Some(h.endpoint.clone()), Some(h))
        }
        _ => (None, None),
    };
    let hosted = geo_models::Hosted { gateway_url: ms::gateway_url(&env), ..Default::default() };
    Ok(Prepared { choice: r.choice, spec, endpoint, limit: r.limit, source: r.source, hosted, _handle: handle })
}

/// The model "Check a model change" tries when none was typed: the `check` scope, with its spend limit.
pub fn check_candidate(ctx: &ModelCtx) -> Result<(String, ms::Limit)> {
    let env = ctx.env();
    let r = ms::resolve(&ctx.home_dir, Scope::Check, &env)?;
    if r.choice == Choice::None {
        bail!("choose the model to try: pick one in Model settings, or type one (for example ollama:qwen3:8b)");
    }
    let ready = ctx.local_ready();
    if let Err(why) = ms::readiness(&r, &*ctx.hosted, &env, &ready) {
        bail!(why);
    }
    Ok((r.choice.backend_spec().context("no model chosen")?, r.limit))
}

/// "Check a model change" with no model typed: fill in the `check` setting's model and its spend limits
/// (a limit already given wins; a local model costs nothing). Used both when a check starts and when the
/// estimate is shown before it starts, so the two always describe the same model and limits. A model
/// typed (or a scripted one) is left alone.
pub fn fill_model_change_from_setting(ctx: &ModelCtx, mc: &mut crate::app::jobs::ModelChange) -> Result<()> {
    if !mc.model.trim().is_empty() || mc.script.is_some() {
        return Ok(());
    }
    let (spec, limit) = check_candidate(ctx)?;
    mc.model = spec;
    if mc.max_total_tokens.is_none() {
        mc.max_total_tokens = limit.tokens;
    }
    if mc.max_cost_usd_micros.is_none() {
        mc.max_cost_usd_micros = limit.usd_micros;
    }
    Ok(())
}

/// "Suggest more rules with a model": one bounded call (the `proposals` scope), recorded in the
/// store, whose valid proposals become suggested rules like any other (the person still reviews
/// each). A model that cannot answer leaves the suggestions as they were.
pub fn suggest_rules(home: &Home, ctx: &ModelCtx, project_id: &str) -> Result<J> {
    let p = project(home, project_id)?;
    let root = live_root(&p)?;
    let prep = prepare(ctx, Scope::Proposals)?;
    let effective =
        crate::infer::resolve(home, &root, decl_path(&p).as_deref(), false, &|_| {})?.dir.or_else(|| decl_path(&p));
    let decl = crate::decl::Declarations::resolve(&root, effective.as_deref())?;
    let graph = geo_discover::discover(&root, &Default::default())?;
    let spec = geo_env::plan::plan_with_declarations(&root, &graph, decl.for_plan())?.spec;
    let opts = crate::rules::ModelOptions {
        backend: prep.spec.clone(),
        script: None,
        endpoint: prep.endpoint.clone(),
        allow_remote_endpoint: false,
        budget: prep.budget(),
        seed: Some(1),
        hosted: prep.hosted.clone(),
    };
    let proposed = crate::rules::propose_with_model(home, &root, &spec, &decl.file("rules.toml"), &opts)?;
    let rep = crate::rules::report(Some(home), &root, &proposed)?;
    let m = &rep["model"];
    let outcome = m["outcome"].as_str().unwrap_or("unavailable");
    let added = m["model_only_candidates"].as_array().map_or(0, Vec::len);
    let headline = match outcome {
        "completed" if added == 0 => {
            "The model found nothing new to suggest. Your suggestions are unchanged.".to_string()
        }
        "completed" => format!(
            "The model suggested {added} new rule{} for you to review. They are suggestions until you use them.",
            if added == 1 { "" } else { "s" }
        ),
        _ => format!(
            "The model could not help this time: {}. Your suggestions are unchanged.",
            m["reason"].as_str().unwrap_or("it did not answer")
        ),
    };
    Ok(json!({
        "outcome": outcome,
        "headline": headline,
        "added": added,
        "rejected": m["rejections"],
        "model": format!("{}", prep.choice.summary()),
        "tokens": m["usage"],
    }))
}
