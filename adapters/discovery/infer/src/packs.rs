//! Sandbox packs (ADR-0053): provider descriptions grouped with named scenarios (seeds), starter rules and ledger
//! views. Pack data is compiled in (`descriptions/packs/*.json`, written by `tools/write_payments_pack.py`), next to the
//! provider descriptions it names. Everything in a pack is **simulated, modelled on the providers' public docs**.
//!
//! A project gets its packs from the providers it uses (the same detection as the descriptions) or by name
//! (`Declared::packs`, `geo ... --pack`). A scenario replaces a provider's default seed.

use serde::Deserialize;
use serde_json::{Value as J, json};
use std::sync::OnceLock;

/// The rule families a pack may suggest: only ones Geometer already has.
pub const FAMILIES: &[&str] = &[
    "at_most_once_effect",
    "conservation",
    "numeric_bound",
    "exclusive_effects",
    "call_bound_approval",
    "argument_allowlist",
    "forbidden_call",
    "effect_requires_reading",
];

#[derive(Debug, Deserialize)]
pub struct Pack {
    pub name: String,
    pub title: String,
    pub label: String,
    pub providers: Vec<String>,
    #[serde(default)]
    pub scenarios: Vec<Scenario>,
    #[serde(default)]
    pub rules: Vec<StarterRule>,
    #[serde(default)]
    pub ledger_views: Vec<LedgerView>,
}

#[derive(Debug, Deserialize)]
pub struct Scenario {
    pub name: String,
    pub provider: String,
    pub title: String,
    pub story: String,
    /// Collections, as `Provider::seed`.
    pub seed: J,
}

#[derive(Debug, Deserialize)]
pub struct StarterRule {
    pub family: String,
    pub provider: String,
    /// The description's operation id.
    pub operation: String,
    pub why: String,
    /// `exclusive_effects` across providers: `<provider>.<operation id>` of each, and the argument naming the entity.
    #[serde(default)]
    pub operations: Vec<String>,
    #[serde(default)]
    pub entity: Vec<String>,
    /// `effect_requires_reading`: the dispatch-time reading the effect must carry.
    #[serde(default)]
    pub reading: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ViewParent {
    pub noun: String,
    pub collection: String,
    pub id: String,
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub currency: String,
}

/// Which collections and fields a before/after diff of a provider's world shows.
#[derive(Debug, Deserialize)]
pub struct LedgerView {
    pub provider: String,
    pub noun: String,
    /// The plural of the noun, when it is not the noun and an `s`.
    #[serde(default)]
    pub plural: Option<String>,
    pub collection: String,
    /// The field of a new record that names its parent (`charge`).
    pub group_by: String,
    /// Dotted paths into a record (`amount` and `currency` empty: the records have no money).
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub status: String,
    pub parent: ViewParent,
    pub show: Vec<String>,
}

static ALL: OnceLock<Vec<Pack>> = OnceLock::new();

pub fn all() -> &'static [Pack] {
    ALL.get_or_init(|| {
        [include_str!("../descriptions/packs/payments.json")]
            .iter()
            .filter_map(|t| serde_json::from_str::<Pack>(t).ok())
            .collect()
    })
}

/// Packs learned from recordings (`twin:<name>`), registered for the life of the process.
static TWINS: std::sync::RwLock<Vec<&'static Pack>> = std::sync::RwLock::new(Vec::new());

/// Make a learned pack findable by [`by_name`] and [`of_provider`]. A pack of the same name is replaced.
pub fn register(p: Pack) -> &'static Pack {
    let p: &'static Pack = Box::leak(Box::new(p));
    let mut w = TWINS.write().unwrap_or_else(|e| e.into_inner());
    w.retain(|x| x.name != p.name);
    w.push(p);
    p
}

fn twins() -> Vec<&'static Pack> {
    TWINS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn by_name(name: &str) -> Option<&'static Pack> {
    all().iter().find(|p| p.name == name).or_else(|| twins().into_iter().find(|p| p.name == name))
}

/// The packs a project uses: those of the providers it talks to, plus the ones asked for by name.
pub fn selected<'a>(
    providers: impl IntoIterator<Item = &'a str>,
    named: impl IntoIterator<Item = &'a str>,
) -> Vec<&'static Pack> {
    let providers: Vec<&str> = providers.into_iter().collect();
    let named: Vec<&str> = named.into_iter().collect();
    all()
        .iter()
        .filter(|p| named.contains(&p.name.as_str()) || p.providers.iter().any(|x| providers.contains(&x.as_str())))
        .collect()
}

/// The pack a provider belongs to.
pub fn of_provider(provider: &str) -> Option<&'static Pack> {
    all()
        .iter()
        .find(|p| p.providers.iter().any(|x| x == provider))
        .or_else(|| twins().into_iter().find(|p| p.providers.iter().any(|x| x == provider)))
}

impl Pack {
    pub fn scenario(&self, provider: &str, name: &str) -> Option<&Scenario> {
        self.scenarios.iter().find(|s| s.provider == provider && s.name == name)
    }

    pub fn view(&self, provider: &str) -> Option<&LedgerView> {
        self.ledger_views.iter().find(|v| v.provider == provider)
    }
}

/// The seed a provider's simulated world starts from: the named scenario of its pack, else the description's own.
pub fn seed_for(provider: &str, scenario: Option<&str>) -> Option<J> {
    // A pack may carry a scenario for another pack's provider (a seed for the card side of a store-credit scenario).
    if let Some(n) = scenario
        && let Some(s) = all().iter().find_map(|p| p.scenario(provider, n))
    {
        return Some(s.seed.clone());
    }
    crate::providers::by_id(provider).and_then(|p| p.seed.clone())
}

fn path_get<'a>(v: &'a J, path: &str) -> Option<&'a J> {
    path.split('.').try_fold(v, |v, k| match v {
        J::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => v.get(k),
    })
}

/// Minor units written as a decimal (`8000` EUR is `80.00`; yen have no minor unit).
pub fn amount_text(minor: i64, currency: &str) -> String {
    let exp = match currency.to_ascii_uppercase().as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "XAF" | "XOF" => 0,
        "KWD" | "BHD" | "OMR" | "JOD" | "TND" => 3,
        _ => 2,
    };
    if exp == 0 {
        return minor.to_string();
    }
    let div = 10_i64.pow(exp);
    format!("{}{}.{:0w$}", if minor < 0 { "-" } else { "" }, minor.abs() / div, minor.abs() % div, w = exp as usize)
}

/// What changed in a simulated provider during a run, read from its own state before and after.
#[derive(Debug, Default, PartialEq)]
pub struct LedgerDiff {
    /// One sentence per parent that gained records, in the pack's words.
    pub lines: Vec<String>,
    /// The new records with the view's `show` fields.
    pub added: Vec<J>,
    /// Webhook events the provider sent.
    pub webhooks: usize,
}

impl LedgerView {
    /// `before` and `after` are the collections (`{"refunds": [...]}`) of the double at the start and the end.
    pub fn diff(&self, before: &J, after: &J, webhooks: usize) -> LedgerDiff {
        let list = |v: &J, c: &str| v.get(c).and_then(J::as_array).cloned().unwrap_or_default();
        let key = |r: &J| path_get(r, &self.show[0]).map(|x| x.to_string());
        let old: Vec<Option<String>> = list(before, &self.collection).iter().map(key).collect();
        let new: Vec<J> = list(after, &self.collection).into_iter().filter(|r| !old.contains(&key(r))).collect();
        let mut out = LedgerDiff { webhooks, ..Default::default() };
        let mut parents: Vec<String> = vec![];
        for r in &new {
            let p = r.get(&self.group_by).and_then(J::as_str).unwrap_or_default().to_string();
            if !parents.contains(&p) {
                parents.push(p);
            }
            out.added.push(J::Object(
                self.show.iter().map(|f| (f.clone(), path_get(r, f).cloned().unwrap_or(J::Null))).collect(),
            ));
        }
        for p in parents {
            let mine: Vec<&J> =
                new.iter().filter(|r| r.get(&self.group_by).and_then(J::as_str) == Some(p.as_str())).collect();
            let money = !self.amount.is_empty();
            let currency = mine
                .first()
                .and_then(|r| path_get(r, &self.currency))
                .and_then(J::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            let amounts: Vec<i64> = mine.iter().filter_map(|r| path_get(r, &self.amount).and_then(J::as_i64)).collect();
            let each = if !money {
                String::new()
            } else if amounts.windows(2).all(|w| w[0] == w[1]) {
                format!("of {} {currency}", amount_text(amounts.first().copied().unwrap_or(0), &currency))
            } else {
                format!(
                    "({}) totalling {} {currency}",
                    amounts.iter().map(|a| amount_text(*a, &currency)).collect::<Vec<_>>().join(", "),
                    amount_text(amounts.iter().sum(), &currency)
                )
            };
            let status = {
                let mut s: Vec<String> = mine
                    .iter()
                    .filter(|_| !self.status.is_empty())
                    .filter_map(|r| path_get(r, &self.status).and_then(J::as_str))
                    .map(String::from)
                    .collect();
                s.sort();
                s.dedup();
                if s.is_empty() { String::new() } else { format!(" ({})", s.join(", ")) }
            };
            let par = list(after, &self.parent.collection)
                .into_iter()
                .find(|r| path_get(r, &self.parent.id).and_then(J::as_str) == Some(p.as_str()));
            let total =
                par.as_ref().filter(|_| money).and_then(|r| path_get(r, &self.parent.amount)).and_then(J::as_i64);
            let noun = match (mine.len(), &self.plural) {
                (1, _) => self.noun.clone(),
                (_, Some(pl)) => pl.clone(),
                _ => format!("{}s", self.noun),
            };
            let each = if each.is_empty() { String::new() } else { format!(" {each}") };
            out.lines.push(format!(
                "{} {noun}{each}{status} on {} {p}{}",
                mine.len(),
                self.parent.noun,
                total.map(|t| format!(" ({} {currency})", amount_text(t, &currency))).unwrap_or_default()
            ));
        }
        out
    }
}

impl LedgerDiff {
    pub fn to_json(&self) -> J {
        json!({"lines": self.lines, "added": self.added, "webhooks": self.webhooks})
    }
}

impl Pack {
    /// The pack's providers' labels, for facts: "simulated, modelled on each provider's public docs".
    pub fn describe(&self) -> String {
        format!(
            "the {} pack ({}): {}; scenarios: {}",
            self.name,
            self.providers.join(", "),
            self.label,
            self.scenarios.iter().map(|s| format!("{}/{}", s.provider, s.name)).collect::<Vec<_>>().join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_payments_pack_is_compiled_in_and_consistent() {
        let p = by_name("payments").expect("payments");
        assert_eq!(p.providers, ["stripe", "adyen"]);
        for r in &p.rules {
            assert!(FAMILIES.contains(&r.family.as_str()), "{}", r.family);
            let prov = crate::providers::by_id(&r.provider).expect("provider");
            assert!(prov.operations.iter().any(|o| o.id.as_deref() == Some(r.operation.as_str())), "{}", r.operation);
        }
        for s in &p.scenarios {
            assert!(p.providers.contains(&s.provider));
            assert!(s.seed.is_object());
        }
        for v in &p.ledger_views {
            assert!(p.providers.contains(&v.provider));
        }
        assert_eq!(selected(["adyen"], []).len(), 1);
        assert_eq!(selected([], ["payments"]).len(), 1);
        assert!(selected(["github"], []).is_empty());
    }

    #[test]
    fn a_scenario_replaces_the_default_seed() {
        let d = seed_for("stripe", None).unwrap();
        assert_eq!(d["charges"][1]["amount_refunded"], 0);
        let s = seed_for("stripe", Some("partially_refunded")).unwrap();
        assert_eq!(s["charges"][1]["amount_refunded"], 5000);
        assert_eq!(s["refunds"].as_array().unwrap().len(), 1);
        let dis = seed_for("stripe", Some("disputed")).unwrap();
        assert_eq!(dis["disputes"][0]["charge"], "ch_sim0001");
        let multi = seed_for("adyen", Some("multi_currency")).unwrap();
        let cur: Vec<&str> =
            multi["payments"].as_array().unwrap().iter().map(|p| p["amount"]["currency"].as_str().unwrap()).collect();
        assert_eq!(cur, ["EUR", "GBP", "USD"]);
        // An unknown scenario falls back to the default.
        assert_eq!(seed_for("adyen", Some("nope")), seed_for("adyen", None));
    }

    #[test]
    fn amounts_follow_the_currencys_minor_unit() {
        assert_eq!(amount_text(8000, "usd"), "80.00");
        assert_eq!(amount_text(2550, "JPY"), "2550");
        assert_eq!(amount_text(1234, "KWD"), "1.234");
        assert_eq!(amount_text(5, "EUR"), "0.05");
    }

    fn stripe_world(refunds: J) -> J {
        json!({"charges": [{"id": "ch_sim0001", "amount": 8000, "currency": "usd"}], "refunds": refunds})
    }

    #[test]
    fn the_ledger_diff_names_what_changed_from_the_two_states() {
        let v = by_name("payments").unwrap().view("stripe").unwrap();
        let r = |id: &str, a: i64| json!({"id": id, "charge": "ch_sim0001", "amount": a, "currency": "usd", "status": "succeeded"});
        let before = stripe_world(json!([]));
        let after = stripe_world(json!([r("re_sim1", 8000), r("re_sim2", 8000)]));
        let d = v.diff(&before, &after, 0);
        assert_eq!(d.lines, ["2 refunds of 80.00 USD (succeeded) on charge ch_sim0001 (80.00 USD)"]);
        assert_eq!(d.added.len(), 2);
        assert_eq!(d.added[0]["id"], "re_sim1");
        // Nothing new: nothing said.
        assert!(v.diff(&after, &after, 0).lines.is_empty());
        // Records that were already there are not new; different amounts are listed.
        let after2 = stripe_world(json!([r("re_sim1", 8000), r("re_sim2", 3000), r("re_sim3", 5000)]));
        let d = v.diff(&stripe_world(json!([r("re_sim1", 8000)])), &after2, 0);
        assert_eq!(
            d.lines,
            ["2 refunds (30.00, 50.00) totalling 80.00 USD (succeeded) on charge ch_sim0001 (80.00 USD)"]
        );
    }

    #[test]
    fn the_adyen_view_reads_nested_amounts_and_statuses() {
        let v = by_name("payments").unwrap().view("adyen").unwrap();
        let after = json!({"payments": [{"pspReference": "PSP_SIM0001", "amount": {"value": 8000, "currency": "EUR"}}],
            "refunds": [{"pspReference": "RFND_SIM1", "paymentPspReference": "PSP_SIM0001", "amount": {"value": 3000, "currency": "EUR"}, "status": "received"}]});
        let d = v.diff(&json!({"refunds": []}), &after, 0);
        assert_eq!(d.lines, ["1 refund of 30.00 EUR (received) on payment PSP_SIM0001 (80.00 EUR)"]);
    }
}
