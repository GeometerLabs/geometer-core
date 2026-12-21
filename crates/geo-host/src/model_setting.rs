//! The model setting (R18, ADR-0031): how Geometer gets model help, chosen once per home and
//! used by two scopes: `proposals` (rule suggestions) and `check` (the model "Check a model
//! change" tries). Each scope is one of `none` (the default: deterministic rule sources only),
//! `local` (a model on this computer, through Ollama), `api` (the person's own
//! OpenAI-compatible endpoint) or `geometer` (Geometer's hosted models, paid).
//!
//! The setting is one small versioned JSON file in the home (`model-setting.json`). It never
//! holds a key: keys and consent belong to the [`Hosted`] seam (the provider boundary's keys and
//! consent: OS keychain, consent per scope and provider host). Resolution, most specific first:
//! an explicit command-line flag (handled by the callers: it bypasses this module), the
//! environment (`GEO_MODEL_PROPOSALS` / `GEO_MODEL_CHECK`, then `GEO_MODEL`), the stored file,
//! then `none`.
//!
//! Nothing here calls a model. Only an explicit "suggest rules" action or a model-change check
//! may use a scope, so `geo ci`, Explore and rule review never call one (R13).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};

pub const FILE: &str = "model-setting.json";
pub const DEFAULT_LOCAL_MODEL: &str = "qwen3:8b";
/// Default spend limit for a hosted choice: one US dollar per run, in millionths of a dollar.
pub const DEFAULT_HOSTED_LIMIT_USD_MICROS: u64 = 1_000_000;
/// ... and 20 000 tokens a run: a provider's price may not be known here, and then only tokens bound the spend.
pub const DEFAULT_HOSTED_LIMIT_TOKENS: u64 = 20_000;

fn default_hosted_limit() -> Limit {
    Limit { usd_micros: Some(DEFAULT_HOSTED_LIMIT_USD_MICROS), tokens: Some(DEFAULT_HOSTED_LIMIT_TOKENS) }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Proposals,
    Check,
}

impl Scope {
    pub const ALL: [Scope; 2] = [Scope::Proposals, Scope::Check];
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Proposals => "proposals",
            Scope::Check => "check",
        }
    }
    pub fn parse(s: &str) -> Result<Scope> {
        match s {
            "proposals" => Ok(Scope::Proposals),
            "check" => Ok(Scope::Check),
            o => bail!("unknown scope {o:?} (proposals or check)"),
        }
    }
    /// What the scope is for, in words.
    pub fn words(self) -> &'static str {
        match self {
            Scope::Proposals => "suggesting rules",
            Scope::Check => "Check a model change",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Choice {
    #[default]
    None,
    Local {
        model: String,
    },
    Api {
        base_url: String,
        model: String,
    },
    Geometer {
        model: String,
    },
}

impl Choice {
    pub fn kind(&self) -> &'static str {
        match self {
            Choice::None => "none",
            Choice::Local { .. } => "local",
            Choice::Api { .. } => "api",
            Choice::Geometer { .. } => "geometer",
        }
    }
    pub fn hosted(&self) -> bool {
        matches!(self, Choice::Api { .. } | Choice::Geometer { .. })
    }
    /// The provider boundary's backend spec (`ollama:<model>`, `openai:<model>@<base_url>`,
    /// `geometer:<model>`), or `None` for no model.
    pub fn backend_spec(&self) -> Option<String> {
        match self {
            Choice::None => None,
            Choice::Local { model } => Some(format!("ollama:{model}")),
            Choice::Api { base_url, model } => Some(format!("openai:{model}@{base_url}")),
            Choice::Geometer { model } => Some(format!("geometer:{model}")),
        }
    }
    /// The provider's host (`host` or `host:port`, as the provider boundary names it) for a hosted
    /// choice: what consent and the key are recorded against. Geometer's is its gateway's.
    pub fn provider_host(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        match self {
            Choice::Api { base_url, .. } => Some(host_of(base_url)),
            Choice::Geometer { .. } => Some(gateway_url(env).map_or_else(|| "geometer".into(), |u| host_of(&u))),
            _ => None,
        }
    }
    /// One line for people.
    pub fn summary(&self) -> String {
        match self {
            Choice::None => "No model (deterministic rule sources only)".into(),
            Choice::Local { model } => format!("Free local model ({model}, runs on this computer)"),
            Choice::Api { base_url, model } => format!("Your own API ({model} at {})", host_of(base_url)),
            Choice::Geometer { model } => format!("Geometer models, paid ({model})"),
        }
    }
}

/// `https://Api.example.com:8443/v1` -> `api.example.com:8443` (what the provider boundary calls the
/// host label: consent and keys are recorded against it).
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |x| x.1);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map_or(auth, |x| x.1);
    auth.to_ascii_lowercase()
}

/// A spend limit for one run. Money applies to priced backends, tokens to backends whose price
/// Geometer does not know. Both optional; a local model costs nothing.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Limit {
    /// Millionths of a US dollar.
    #[serde(default)]
    pub usd_micros: Option<u64>,
    #[serde(default)]
    pub tokens: Option<u64>,
}

impl Limit {
    /// The provider budget a limit gives, on top of the defaults.
    pub fn apply(&self, mut b: geo_models::Budget) -> geo_models::Budget {
        if let Some(t) = self.tokens {
            // Prompt and answer share the limit: four fifths to the prompt, one fifth to the answer.
            b.max_prompt_tokens = b.max_prompt_tokens.min((t * 4 / 5).min(u32::MAX as u64) as u32);
            b.max_output_tokens = b.max_output_tokens.min((t / 5).clamp(1, u32::MAX as u64) as u32);
            b.max_total_tokens = Some(t.min(u32::MAX as u64) as u32);
        }
        if let Some(m) = self.usd_micros {
            b.max_cost_usd_micros = m;
        }
        b
    }
    pub fn words(&self) -> String {
        match (self.usd_micros, self.tokens) {
            (None, None) => "no limit set".into(),
            (Some(m), None) => format!("up to ${:.2} a run", m as f64 / 1e6),
            (None, Some(t)) => format!("up to {t} tokens a run"),
            (Some(m), Some(t)) => format!("up to ${:.2} and {t} tokens a run", m as f64 / 1e6),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Asked {
    /// The first-run question has not been put to the person.
    #[default]
    Never,
    /// "Not now": remembered, never asked again (the Model screen is always there).
    NotNow,
    /// The person chose (including "no model").
    Answered,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ScopeSetting {
    #[serde(default)]
    pub choice: Choice,
    #[serde(default)]
    pub limit: Limit,
    #[serde(default)]
    pub asked: Asked,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Setting {
    pub version: u32,
    #[serde(default)]
    pub proposals: ScopeSetting,
    #[serde(default)]
    pub check: ScopeSetting,
}

impl Default for Setting {
    fn default() -> Self {
        Setting { version: 1, proposals: Default::default(), check: Default::default() }
    }
}

impl Setting {
    pub fn scope(&self, s: Scope) -> &ScopeSetting {
        match s {
            Scope::Proposals => &self.proposals,
            Scope::Check => &self.check,
        }
    }
    pub fn scope_mut(&mut self, s: Scope) -> &mut ScopeSetting {
        match s {
            Scope::Proposals => &mut self.proposals,
            Scope::Check => &mut self.check,
        }
    }
}

pub fn path(home_dir: &Path) -> PathBuf {
    home_dir.join(FILE)
}

/// The stored setting. A missing file is the default (no model); a file written by a newer
/// Geometer or damaged is refused in words rather than guessed at.
pub fn load(home_dir: &Path) -> Result<Setting> {
    let p = path(home_dir);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Setting::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    let s: Setting = serde_json::from_str(&text).with_context(|| {
        format!("{} is not a model setting Geometer can read; remove it to start again", p.display())
    })?;
    if s.version > 1 {
        bail!("{} was written by a newer Geometer (setting version {}); update Geometer", p.display(), s.version);
    }
    Ok(s)
}

/// Write atomically (temp file, then rename), mode 0600.
pub fn save(home_dir: &Path, s: &Setting) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(home_dir)?;
    let tmp = home_dir.join(format!("{FILE}.tmp{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(s)?.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path(home_dir))?;
    Ok(())
}

// ------------------------------------------------------------------ resolution

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// `GEO_MODEL_PROPOSALS`, `GEO_MODEL_CHECK` or `GEO_MODEL` (the variable's name).
    Env(String),
    Setting,
    /// Nothing chosen: no model.
    Default,
}

impl Source {
    pub fn label(&self) -> String {
        match self {
            Source::Env(v) => format!("the {v} environment variable"),
            Source::Setting => "your setting".into(),
            Source::Default => "the default".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub scope: Scope,
    pub choice: Choice,
    pub limit: Limit,
    pub source: Source,
}

/// Parse a model spec as the environment (and `geo model use`) write it:
/// `none`, `local`, `local:<model>` (or `ollama:<model>`), `api:<model>@<base_url>` (or
/// `openai:<model>@<base_url>`), `geometer`, `geometer:<model>`.
pub fn parse_spec(spec: &str) -> Result<Choice> {
    let spec = spec.trim();
    let (kind, rest) = spec.split_once(':').map_or((spec, ""), |(k, r)| (k, r));
    match kind {
        "" | "none" | "off" => Ok(Choice::None),
        "local" | "ollama" => {
            Ok(Choice::Local { model: if rest.is_empty() { DEFAULT_LOCAL_MODEL.into() } else { rest.to_string() } })
        }
        "api" | "openai" => {
            let (model, base) = rest
                .split_once('@')
                .filter(|(m, b)| !m.is_empty() && !b.is_empty())
                .with_context(|| format!("{spec:?}: write an API model as api:<model>@<base url>"))?;
            Ok(Choice::Api { base_url: base.to_string(), model: model.to_string() })
        }
        "geometer" => Ok(Choice::Geometer { model: if rest.is_empty() { "default".into() } else { rest.to_string() } }),
        other => bail!("unknown model choice {other:?} (none, local, api or geometer)"),
    }
}

/// The scope's model choice. `env` reads an environment variable (injected for tests).
pub fn resolve(home_dir: &Path, scope: Scope, env: &dyn Fn(&str) -> Option<String>) -> Result<Resolved> {
    let stored = load(home_dir)?;
    let limit = stored.scope(scope).limit.clone();
    let names = [format!("GEO_MODEL_{}", scope.as_str().to_ascii_uppercase()), "GEO_MODEL".to_string()];
    for n in names {
        if let Some(v) = env(&n).filter(|v| !v.trim().is_empty()) {
            let choice = parse_spec(&v).with_context(|| n.to_string())?;
            let limit = match (&choice, limit.clone()) {
                (c, l) if c.hosted() && l == Limit::default() => default_hosted_limit(),
                (_, l) => l,
            };
            return Ok(Resolved { scope, choice, limit, source: Source::Env(n) });
        }
    }
    let s = stored.scope(scope);
    let source = if s.choice == Choice::None && s.asked == Asked::Never { Source::Default } else { Source::Setting };
    Ok(Resolved { scope, choice: s.choice.clone(), limit, source })
}

pub fn resolve_env(home_dir: &Path, scope: Scope) -> Result<Resolved> {
    resolve(home_dir, scope, &|n| std::env::var(n).ok())
}

// ------------------------------------------------------------------ hosted seam

/// Keys and consent for hosted choices: [`Connected`] is the real one (the provider boundary's
/// keys and consent); tests pass a fake, so they never touch the Keychain.
pub trait Hosted: Send + Sync {
    fn has_key(&self, scope: Scope, host: &str) -> bool;
    fn store_key(&self, scope: Scope, host: &str, key: &str) -> Result<()>;
    fn has_consent(&self, scope: Scope, host: &str) -> bool;
    fn record_consent(&self, scope: Scope, host: &str) -> Result<()>;
}

/// Keys and consent through the provider boundary (`geo_models::keys` and `geo_models::consent`): the
/// macOS Keychain (else a 0600 file in the home) for keys, and `<home>/model-consent.json` for the
/// agreement per use and provider host. `GEO_MODEL_CONSENT` (CI) also counts as agreement.
pub struct Connected {
    home: PathBuf,
    store: geo_models::keys::Store,
}

impl Connected {
    /// In a named key store (tests use the file store so the real Keychain is never touched).
    pub fn with_store(home: &Path, store: geo_models::keys::Store) -> Connected {
        Connected { home: home.to_path_buf(), store }
    }
}

fn provider_scope(s: Scope) -> geo_models::Scope {
    match s {
        Scope::Proposals => geo_models::Scope::Proposals,
        Scope::Check => geo_models::Scope::Check,
    }
}

impl Hosted for Connected {
    fn has_key(&self, _: Scope, host: &str) -> bool {
        geo_models::keys::load_stored(self.store, Some(&self.home), host).is_some()
            || std::env::var(geo_models::keys::ENV_KEY).is_ok_and(|k| !k.trim().is_empty())
    }
    fn store_key(&self, _: Scope, host: &str, key: &str) -> Result<()> {
        geo_models::keys::store_with(self.store, &self.home, host, key).map(|_| ()).map_err(|e| anyhow::anyhow!(e))
    }
    fn has_consent(&self, s: Scope, host: &str) -> bool {
        geo_models::consent::check(Some(&self.home), provider_scope(s), host, false).is_some()
    }
    fn record_consent(&self, s: Scope, host: &str) -> Result<()> {
        geo_models::consent::grant(&self.home, provider_scope(s), host).map(|_| ()).map_err(|e| anyhow::anyhow!(e))
    }
}

pub fn default_hosted(home_dir: &Path) -> std::sync::Arc<dyn Hosted> {
    std::sync::Arc::new(Connected::with_store(home_dir, geo_models::keys::default_store()))
}

/// Whether Geometer's hosted models are reachable from here: only when a gateway is configured
/// (`GEO_MODEL_GATEWAY_URL`). The gateway is built elsewhere; until then the option says so.
pub fn gateway_url(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    env("GEO_MODEL_GATEWAY_URL").filter(|v| !v.trim().is_empty())
}

/// The plain-words notice shown once, before a hosted choice is recorded.
pub fn consent_notice(host: &str) -> String {
    format!(
        "Choosing this sends excerpts of your code (tests, docs, source files and database schema) to {host} to ask for rule suggestions. They leave this computer. Geometer sends nothing to a hosted model unless you choose it here, and you can switch back to no model at any time."
    )
}

// ------------------------------------------------------------------ changing it

#[derive(Deserialize, Default, Debug, Clone)]
#[serde(default)]
pub struct SetRequest {
    /// `proposals`, `check`; empty means both.
    pub scope: Option<String>,
    /// `none`, `local`, `api`, `geometer`, or `not_now` (the first-run question's "Not now").
    pub choice: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    /// The API key (stored through [`Hosted`], never in the setting file).
    pub key: Option<String>,
    pub limit: Option<Limit>,
    /// The person has read the notice that code leaves this computer.
    pub consent: bool,
}

#[derive(Debug)]
pub enum SetOutcome {
    Saved(Setting),
    /// The person has not yet agreed that code leaves this computer for this provider.
    NeedsConsent {
        host: String,
        notice: String,
    },
}

fn check_base_url(u: &str) -> Result<()> {
    let u = u.trim();
    let host = host_of(u);
    if host.is_empty() {
        bail!("{u:?} is not a web address; write it like https://api.example.com/v1");
    }
    let loopback = host == "localhost" || host.starts_with("127.") || host == "::1";
    if u.starts_with("https://") || (u.starts_with("http://") && loopback) {
        return Ok(());
    }
    bail!("the API address must start with https:// (plain http is only accepted for this computer)")
}

/// Apply a change. Hosted choices need a key and recorded consent first.
pub fn set(
    home_dir: &Path,
    hosted: &dyn Hosted,
    env: &dyn Fn(&str) -> Option<String>,
    req: &SetRequest,
) -> Result<SetOutcome> {
    let scopes: Vec<Scope> = match req.scope.as_deref().filter(|s| !s.is_empty() && *s != "both") {
        Some(s) => vec![Scope::parse(s)?],
        None => Scope::ALL.to_vec(),
    };
    let mut setting = load(home_dir)?;
    if req.choice == "not_now" {
        for s in &scopes {
            let sc = setting.scope_mut(*s);
            if sc.asked == Asked::Never {
                sc.asked = Asked::NotNow;
            }
        }
        save(home_dir, &setting)?;
        return Ok(SetOutcome::Saved(setting));
    }
    let model = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let choice = match req.choice.as_str() {
        "none" => Choice::None,
        "local" => {
            let m = model.unwrap_or(DEFAULT_LOCAL_MODEL);
            if geo_models::cloud_name(m) {
                bail!(
                    "{m} is a cloud model: it would send code off this computer and may cost money. Choose \"Your own API\" or a model that runs here."
                );
            }
            Choice::Local { model: m.to_string() }
        }
        "api" => {
            let base = req.base_url.as_deref().map(str::trim).filter(|b| !b.is_empty());
            let (Some(base), Some(m)) = (base, model) else {
                bail!("Your own API needs the address (for example https://api.openai.com/v1) and the model name");
            };
            check_base_url(base)?;
            Choice::Api { base_url: base.trim_end_matches('/').to_string(), model: m.to_string() }
        }
        "geometer" => {
            if gateway_url(env).is_none() {
                bail!("Geometer models are not available yet. Choose a free option, or no model.");
            }
            Choice::Geometer { model: model.unwrap_or("default").to_string() }
        }
        o => bail!("unknown model choice {o:?} (none, local, api or geometer)"),
    };
    if let Some(host) = choice.provider_host(env) {
        for s in &scopes {
            if !hosted.has_consent(*s, &host) && !req.consent {
                return Ok(SetOutcome::NeedsConsent { host: host.clone(), notice: consent_notice(&host) });
            }
        }
        if let Some(k) = req.key.as_deref().filter(|k| !k.is_empty()) {
            for s in &scopes {
                hosted.store_key(*s, &host, k)?;
            }
        }
        // A key may also come from the environment for CI; here one must be stored. Geometer's paid
        // models take the token the person was given (kept under the gateway's host, like a key).
        for s in &scopes {
            if !hosted.has_key(*s, &host) {
                bail!(
                    "{} needs {}: paste it so Geometer can keep it protected (it is never written to the setting file)",
                    if matches!(choice, Choice::Api { .. }) { "Your own API" } else { "Geometer models" },
                    if matches!(choice, Choice::Api { .. }) { "its key" } else { "your Geometer token" }
                );
            }
        }
        for s in &scopes {
            if !hosted.has_consent(*s, &host) {
                hosted.record_consent(*s, &host)?;
            }
        }
    }
    for s in scopes {
        let sc = setting.scope_mut(s);
        sc.choice = choice.clone();
        sc.asked = Asked::Answered;
        sc.limit = match (&req.limit, choice.hosted()) {
            // A money limit alone cannot bound a price Geometer does not know: tokens always apply.
            (Some(l), true) => Limit { tokens: l.tokens.or(Some(DEFAULT_HOSTED_LIMIT_TOKENS)), ..l.clone() },
            (Some(l), false) => l.clone(),
            (None, true) if sc.limit == Limit::default() => default_hosted_limit(),
            (None, true) => sc.limit.clone(),
            (None, false) => Limit::default(),
        };
    }
    save(home_dir, &setting)?;
    Ok(SetOutcome::Saved(setting))
}

// ------------------------------------------------------------------ status

/// Whether a resolved scope can be used now, and if not why (plain words).
pub fn readiness(
    r: &Resolved,
    hosted: &dyn Hosted,
    env: &dyn Fn(&str) -> Option<String>,
    local_ready: &dyn Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    match &r.choice {
        Choice::None => Err("No model is chosen. Geometer uses its rule sources alone.".into()),
        Choice::Local { model } => local_ready(model),
        Choice::Api { .. } | Choice::Geometer { .. } => {
            let host = r.choice.provider_host(env).unwrap_or_default();
            if matches!(r.choice, Choice::Geometer { .. }) && gateway_url(env).is_none() {
                return Err("Geometer models are not available yet.".into());
            }
            // A choice made through the environment is explicit for CI, but the agreement that code
            // leaves this computer is still required: stored by the app, or GEO_MODEL_CONSENT in CI.
            if !hosted.has_consent(r.scope, &host) {
                return Err(format!(
                    "You have not agreed yet that code excerpts go to {host}. Choose it in Model settings (or set GEO_MODEL_CONSENT={} in CI).",
                    r.scope.as_str()
                ));
            }
            let has_key = hosted.has_key(r.scope, &host) || env("GEO_MODEL_API_KEY").is_some_and(|k| !k.is_empty());
            if !has_key {
                return Err(if matches!(r.choice, Choice::Api { .. }) {
                    format!("No API key is stored for {host}.")
                } else {
                    "No Geometer token is stored. Paste the one you were given in Model settings.".to_string()
                });
            }
            Ok(())
        }
    }
}

/// JSON view of one scope for the workspace and `geo model --json`.
pub fn scope_view(
    home_dir: &Path,
    scope: Scope,
    hosted: &dyn Hosted,
    env: &dyn Fn(&str) -> Option<String>,
    local_ready: &dyn Fn(&str) -> Result<(), String>,
) -> Result<J> {
    let r = resolve(home_dir, scope, env)?;
    let stored = load(home_dir)?;
    let ready = readiness(&r, hosted, env, local_ready);
    let host = r.choice.provider_host(env);
    Ok(json!({
        "scope": scope.as_str(),
        "uses": scope.words(),
        "choice": r.choice,
        "summary": r.choice.summary(),
        "source": match &r.source { Source::Env(v) => json!({"kind": "env", "name": v}), Source::Setting => json!({"kind": "setting"}), Source::Default => json!({"kind": "default"}) },
        "source_words": r.source.label(),
        "asked": stored.scope(scope).asked,
        "limit": r.limit,
        "limit_words": r.limit.words(),
        "ready": ready.is_ok(),
        "note": ready.err(),
        "provider_host": host,
        "consent": host.as_deref().is_some_and(|h| hosted.has_consent(scope, h)),
        "key_stored": host.as_deref().is_some_and(|h| hosted.has_key(scope, h)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Fake {
        pub keys: Mutex<HashMap<(Scope, String), String>>,
        pub consent: Mutex<Vec<(Scope, String)>>,
    }
    impl Hosted for Fake {
        fn has_key(&self, s: Scope, h: &str) -> bool {
            self.keys.lock().unwrap().contains_key(&(s, h.into()))
        }
        fn store_key(&self, s: Scope, h: &str, k: &str) -> Result<()> {
            self.keys.lock().unwrap().insert((s, h.into()), k.into());
            Ok(())
        }
        fn has_consent(&self, s: Scope, h: &str) -> bool {
            self.consent.lock().unwrap().contains(&(s, h.into()))
        }
        fn record_consent(&self, s: Scope, h: &str) -> Result<()> {
            self.consent.lock().unwrap().push((s, h.into()));
            Ok(())
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let v: Vec<(String, String)> = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        move |n| v.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
    }

    #[test]
    fn default_is_no_model_and_nothing_is_written() {
        let d = tempfile::tempdir().unwrap();
        let r = resolve(d.path(), Scope::Proposals, &env_of(&[])).unwrap();
        assert_eq!(r.choice, Choice::None);
        assert_eq!(r.source, Source::Default);
        assert!(!path(d.path()).exists());
    }

    #[test]
    fn order_is_scope_env_then_general_env_then_file_then_none() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let no_env = env_of(&[]);
        let req = SetRequest { scope: Some("proposals".into()), choice: "local".into(), ..Default::default() };
        assert!(matches!(set(d.path(), &fake, &no_env, &req).unwrap(), SetOutcome::Saved(_)));
        // The file is used when no variable is set.
        let r = resolve(d.path(), Scope::Proposals, &no_env).unwrap();
        assert_eq!(r.choice, Choice::Local { model: "qwen3:8b".into() });
        assert_eq!(r.source, Source::Setting);
        // The other scope was not touched.
        assert_eq!(resolve(d.path(), Scope::Check, &no_env).unwrap().choice, Choice::None);
        // GEO_MODEL beats the file, for both scopes.
        let e = env_of(&[("GEO_MODEL", "local:tiny")]);
        assert_eq!(resolve(d.path(), Scope::Proposals, &e).unwrap().choice, Choice::Local { model: "tiny".into() });
        assert_eq!(resolve(d.path(), Scope::Check, &e).unwrap().choice, Choice::Local { model: "tiny".into() });
        // The scope's own variable beats GEO_MODEL.
        let e = env_of(&[("GEO_MODEL", "local:tiny"), ("GEO_MODEL_CHECK", "none")]);
        assert_eq!(resolve(d.path(), Scope::Check, &e).unwrap().choice, Choice::None);
        assert_eq!(resolve(d.path(), Scope::Proposals, &e).unwrap().choice, Choice::Local { model: "tiny".into() });
        // An empty variable is not a choice.
        let e = env_of(&[("GEO_MODEL", " ")]);
        assert_eq!(resolve(d.path(), Scope::Proposals, &e).unwrap().source, Source::Setting);
        // A bad variable is an error naming the variable, not silently ignored.
        let e = env_of(&[("GEO_MODEL", "gpt")]);
        let err = format!("{:#}", resolve(d.path(), Scope::Proposals, &e).unwrap_err());
        assert!(err.contains("GEO_MODEL") && err.contains("unknown model choice"), "{err}");
    }

    #[test]
    fn specs_parse_and_map_to_backends() {
        assert_eq!(parse_spec("none").unwrap(), Choice::None);
        let c = parse_spec("api:gpt-4o-mini@https://api.openai.com/v1").unwrap();
        assert_eq!(c.backend_spec().unwrap(), "openai:gpt-4o-mini@https://api.openai.com/v1");
        assert_eq!(c.provider_host(&env_of(&[])).unwrap(), "api.openai.com");
        assert_eq!(parse_spec("ollama:qwen3:8b").unwrap().backend_spec().unwrap(), "ollama:qwen3:8b");
        assert_eq!(parse_spec("geometer").unwrap().backend_spec().unwrap(), "geometer:default");
        let gw = env_of(&[("GEO_MODEL_GATEWAY_URL", "https://GW.example.com:8443/v1")]);
        assert_eq!(parse_spec("geometer").unwrap().provider_host(&gw).unwrap(), "gw.example.com:8443");
        assert!(parse_spec("api:onlymodel").is_err());
        assert_eq!(host_of("https://user@Example.com:8443/v1"), "example.com:8443");
        assert_eq!(host_of("https://api.openai.com/v1"), "api.openai.com");
    }

    #[test]
    fn a_hosted_choice_needs_the_notice_then_a_key_and_records_consent_per_scope() {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let no_env = env_of(&[]);
        let mut req = SetRequest {
            scope: Some("proposals".into()),
            choice: "api".into(),
            model: Some("m".into()),
            base_url: Some("https://api.example.com/v1/".into()),
            key: Some("sk-secret".into()),
            ..Default::default()
        };
        match set(d.path(), &fake, &no_env, &req).unwrap() {
            SetOutcome::NeedsConsent { host, notice } => {
                assert_eq!(host, "api.example.com");
                assert!(notice.contains("leave this computer"));
            }
            o => panic!("{o:?}"),
        }
        // Nothing was stored or recorded by the refusal.
        assert!(fake.keys.lock().unwrap().is_empty() && fake.consent.lock().unwrap().is_empty());
        assert!(!path(d.path()).exists());
        req.consent = true;
        assert!(matches!(set(d.path(), &fake, &no_env, &req).unwrap(), SetOutcome::Saved(_)));
        assert!(fake.has_consent(Scope::Proposals, "api.example.com"));
        assert!(!fake.has_consent(Scope::Check, "api.example.com"), "consent is per scope");
        let s = load(d.path()).unwrap();
        assert_eq!(
            s.proposals.choice,
            Choice::Api { base_url: "https://api.example.com/v1".into(), model: "m".into() }
        );
        assert_eq!(s.proposals.limit, default_hosted_limit());
        // The key is never in the setting file.
        assert!(!std::fs::read_to_string(path(d.path())).unwrap().contains("sk-secret"));
        // The other scope needs its own agreement.
        req.scope = Some("check".into());
        req.consent = false;
        assert!(matches!(set(d.path(), &fake, &no_env, &req).unwrap(), SetOutcome::NeedsConsent { .. }));
    }

    #[test]
    fn connected_keys_and_consent_use_the_provider_boundary_files_and_never_the_keychain_here() {
        let d = tempfile::tempdir().unwrap();
        let c = Connected::with_store(d.path(), geo_models::keys::Store::File);
        let host = "api.example.com";
        assert!(!c.has_consent(Scope::Proposals, host));
        c.record_consent(Scope::Proposals, host).unwrap();
        assert!(c.has_consent(Scope::Proposals, host));
        assert!(!c.has_consent(Scope::Check, host), "consent is per scope");
        assert!(!c.has_consent(Scope::Proposals, "other.example.com"), "and per provider host");
        c.store_key(Scope::Proposals, host, "sk-abc123").unwrap();
        assert!(c.has_key(Scope::Check, host), "a key belongs to the provider host");
        let f = d.path().join("model-keys").join(host);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        // The setting file never holds the key, the consent file holds no key either.
        let req = SetRequest {
            scope: Some("proposals".into()),
            choice: "api".into(),
            model: Some("m".into()),
            base_url: Some("https://api.example.com/v1".into()),
            ..Default::default()
        };
        assert!(matches!(set(d.path(), &c, &env_of(&[]), &req).unwrap(), SetOutcome::Saved(_)));
        for f in [path(d.path()), geo_models::consent::file(d.path())] {
            assert!(!std::fs::read_to_string(f).unwrap().contains("sk-abc123"));
        }
    }

    #[test]
    fn geometer_models_need_the_token_stored_under_the_gateway_host_and_the_agreement() {
        let d = tempfile::tempdir().unwrap();
        let f = Fake::default();
        let e = env_of(&[("GEO_MODEL_GATEWAY_URL", "https://gw.example.com:8443/v1")]);
        let mut req = SetRequest {
            scope: Some("proposals".into()),
            choice: "geometer".into(),
            consent: true,
            ..Default::default()
        };
        let err = set(d.path(), &f, &e, &req).unwrap_err().to_string();
        assert!(err.contains("Geometer token"), "{err}");
        assert!(!path(d.path()).exists());
        req.key = Some("gm-secret".into());
        assert!(matches!(set(d.path(), &f, &e, &req).unwrap(), SetOutcome::Saved(_)));
        assert!(f.has_key(Scope::Proposals, "gw.example.com:8443"));
        assert!(f.has_consent(Scope::Proposals, "gw.example.com:8443"));
        assert!(!std::fs::read_to_string(path(d.path())).unwrap().contains("gm-secret"));
        let r = resolve(d.path(), Scope::Proposals, &e).unwrap();
        assert!(readiness(&r, &f, &e, &|_: &str| Ok(())).is_ok());
        let g = Fake::default();
        assert!(readiness(&r, &g, &e, &|_: &str| Ok(())).unwrap_err().contains("not agreed"));
    }

    #[test]
    fn geometer_models_say_they_are_unavailable_without_a_gateway() {
        let d = tempfile::tempdir().unwrap();
        let req = SetRequest { choice: "geometer".into(), ..Default::default() };
        let e = set(d.path(), &Fake::default(), &env_of(&[]), &req).unwrap_err();
        assert!(format!("{e}").contains("not available yet"));
        let e = env_of(&[("GEO_MODEL_GATEWAY_URL", "https://gw.example.com")]);
        assert!(matches!(set(d.path(), &Fake::default(), &e, &req).unwrap(), SetOutcome::NeedsConsent { .. }));
    }

    #[test]
    fn cloud_names_and_plain_http_api_addresses_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let f = Fake::default();
        let e = env_of(&[]);
        let req = SetRequest { choice: "local".into(), model: Some("gpt-oss:120b-cloud".into()), ..Default::default() };
        assert!(format!("{}", set(d.path(), &f, &e, &req).unwrap_err()).contains("cloud model"));
        let req = SetRequest {
            choice: "api".into(),
            model: Some("m".into()),
            base_url: Some("http://api.example.com/v1".into()),
            ..Default::default()
        };
        assert!(format!("{}", set(d.path(), &f, &e, &req).unwrap_err()).contains("https://"));
    }

    #[test]
    fn not_now_is_remembered_and_never_overrides_a_choice() {
        let d = tempfile::tempdir().unwrap();
        let f = Fake::default();
        let e = env_of(&[]);
        let req = SetRequest { scope: Some("proposals".into()), choice: "not_now".into(), ..Default::default() };
        set(d.path(), &f, &e, &req).unwrap();
        let s = load(d.path()).unwrap();
        assert_eq!(s.proposals.asked, Asked::NotNow);
        assert_eq!(s.proposals.choice, Choice::None);
        assert_eq!(s.check.asked, Asked::Never);
        let req = SetRequest { scope: Some("proposals".into()), choice: "local".into(), ..Default::default() };
        set(d.path(), &f, &e, &req).unwrap();
        set(
            d.path(),
            &f,
            &e,
            &SetRequest { scope: Some("proposals".into()), choice: "not_now".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(load(d.path()).unwrap().proposals.asked, Asked::Answered);
    }

    #[test]
    fn a_newer_or_damaged_file_is_refused_not_guessed_at() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(path(d.path()), "{\"version\": 9}").unwrap();
        assert!(format!("{:#}", load(d.path()).unwrap_err()).contains("newer Geometer"));
        std::fs::write(path(d.path()), "nonsense").unwrap();
        assert!(format!("{:#}", load(d.path()).unwrap_err()).contains("remove it to start again"));
    }

    #[test]
    fn limits_become_budgets() {
        let l = Limit { usd_micros: Some(500_000), tokens: Some(1000) };
        let b = l.apply(geo_models::Budget::default());
        assert_eq!((b.max_prompt_tokens, b.max_output_tokens, b.max_cost_usd_micros), (800, 200, 500_000));
        assert_eq!(b.max_total_tokens, Some(1000), "with a token limit the price need not be known");
        assert_eq!(Limit::default().apply(geo_models::Budget::default()), geo_models::Budget::default());
    }

    #[test]
    fn an_environment_choice_of_a_hosted_model_still_needs_the_agreement() {
        let d = tempfile::tempdir().unwrap();
        let f = Fake::default();
        let spec = "api:m@https://api.example.com/v1";
        let e = env_of(&[("GEO_MODEL", spec), ("GEO_MODEL_API_KEY", "k")]);
        let r = resolve(d.path(), Scope::Proposals, &e).unwrap();
        let ready = |_: &str| Ok(());
        let why = readiness(&r, &f, &e, &ready).unwrap_err();
        assert!(why.contains("not agreed") && why.contains("GEO_MODEL_CONSENT=proposals"), "{why}");
        f.record_consent(Scope::Proposals, "api.example.com").unwrap();
        assert!(readiness(&r, &f, &e, &ready).is_ok());
        let e = env_of(&[("GEO_MODEL", spec)]);
        assert!(readiness(&r, &f, &e, &ready).unwrap_err().contains("No API key"));
    }
}
