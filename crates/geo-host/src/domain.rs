//! Adaptive context: the agent's own words. A domain is one small data file (`domains/*.toml`): the words the
//! story uses, hints for guessing it from an agent's tools, rules to suggest (only families the engine has),
//! examples and the reviewer's title. A new domain is a new file plus one line in [`FILES`]; the flow, the
//! checks and the claims never change. The chosen domain is stored per project; the guess never blocks.

use crate::home::Home;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILES: &[&str] = &[
    include_str!("../domains/payments.toml"),
    include_str!("../domains/games.toml"),
    include_str!("../domains/support.toml"),
    include_str!("../domains/bookings.toml"),
    include_str!("../domains/purchasing.toml"),
    include_str!("../domains/lending.toml"),
    include_str!("../domains/claims.toml"),
    include_str!("../domains/lab.toml"),
    include_str!("../domains/access.toml"),
    include_str!("../domains/generic.toml"),
];

pub const NS: &str = "app-domain";

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct RuleTemplate {
    pub family: String,
    pub text: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct Domain {
    pub id: String,
    pub label: String,
    pub noun: String,
    pub reviewer: String,
    /// The practice world offered first (`payments` or `games`).
    pub practice: String,
    #[serde(default)]
    pub hints: Vec<String>,
    /// Engine word -> this domain's word, longest first ("refunded" -> "restored").
    #[serde(default)]
    pub words: Vec<(String, String)>,
    /// A key field's noun -> this domain's noun, only where a story names a record by its id ("order o-1" reads
    /// "ticket o-1"). "The order the calls went through in" is not a record, so it keeps its word.
    #[serde(default)]
    pub nouns: Vec<(String, String)>,
    #[serde(default)]
    pub examples: Vec<String>,
    #[serde(default, rename = "rule")]
    pub rules: Vec<RuleTemplate>,
}

pub fn all() -> &'static [Domain] {
    static ALL: OnceLock<Vec<Domain>> = OnceLock::new();
    ALL.get_or_init(|| FILES.iter().map(|t| toml::from_str(t).expect("a domain file is valid")).collect())
}

pub fn get(id: &str) -> Option<&'static Domain> {
    all().iter().find(|d| d.id == id)
}

/// Lower-case words of a name, split on punctuation and camelCase ("get_tripDetails" -> get, trip, details).
fn tokens(name: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if (!c.is_alphanumeric() || (c.is_uppercase() && prev_lower)) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
        }
        prev_lower = c.is_lowercase();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn hit(d: &Domain, name: &str) -> bool {
    tokens(name).iter().any(|t| d.hints.iter().any(|h| t == h || (h.len() >= 4 && t.starts_with(h.as_str()))))
}

/// The best-fitting domain for an agent's tool, operation, task and folder names: the one that matches the most
/// distinct names. Nothing matching gives "generic". Ties go to the earlier domain in [`FILES`].
pub fn guess<S: AsRef<str>>(names: &[S]) -> &'static Domain {
    let mut seen: Vec<&str> = names.iter().map(|n| n.as_ref()).collect();
    seen.sort();
    seen.dedup();
    let mut best = (0, get("generic").expect("the generic domain exists"));
    for d in all() {
        let n = seen.iter().filter(|s| hit(d, s)).count();
        if n > best.0 {
            best = (n, d);
        }
    }
    best.1
}

/// A record's noun before its id: a word of `nouns` followed by a space and a token with a digit in it.
pub fn apply_nouns(d: &Domain, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let start = rest.find(|c: char| c.is_alphabetic()).unwrap_or(rest.len());
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        let next: String = tail.strip_prefix(' ').unwrap_or("").chars().take_while(|c| !c.is_whitespace()).collect();
        let by_id = tail.starts_with(' ') && next.chars().any(|c| c.is_ascii_digit());
        match d.nouns.iter().find(|(from, _)| by_id && *from == word.to_lowercase()) {
            Some((_, to)) if word.starts_with(char::is_uppercase) => {
                let mut c = to.chars();
                out.extend(c.next().map(|f| f.to_uppercase().collect::<String>()));
                out.push_str(c.as_str());
            }
            Some((_, to)) => out.push_str(to),
            None => out.push_str(word),
        }
        rest = tail;
    }
    out
}

/// Replace the engine's words with the domain's, whole words only (`order_id` is left alone), keeping a leading
/// capital. Applying it twice changes nothing more.
pub fn apply(d: &Domain, text: &str) -> String {
    if d.words.is_empty() {
        return text.to_string();
    }
    let text = &apply_nouns(d, text);
    fn flush(d: &Domain, word: &mut String, out: &mut String) {
        if word.is_empty() {
            return;
        }
        let lower = word.to_lowercase();
        match d.words.iter().find(|(from, _)| *from == lower) {
            Some((_, to)) if word.chars().next().is_some_and(char::is_uppercase) => {
                let mut c = to.chars();
                out.extend(c.next().map(|f| f.to_uppercase().collect::<String>()));
                out.push_str(c.as_str());
            }
            Some((_, to)) => out.push_str(to),
            None => out.push_str(word),
        }
        word.clear();
    }
    let (mut out, mut word) = (String::with_capacity(text.len()), String::new());
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(d, &mut word, &mut out);
            out.push(c);
        }
    }
    flush(d, &mut word, &mut out);
    out
}

/// The names a project's agent goes by: folder, declared tools and their operations, inferred tools and tasks.
pub fn names_of(home: &Home, p: &crate::app::Project) -> Vec<String> {
    let mut names = vec![p.name.clone()];
    let decl = p.declarations.as_deref().map(PathBuf::from).unwrap_or_else(|| Path::new(&p.root).join(".geometer"));
    for c in crate::app::story::tools_of(Path::new(&p.root), &decl) {
        names.push(c.tool.as_str().to_string());
        names.push(c.operation.clone());
    }
    if let Ok(Some(r)) = crate::app::last_readiness(home, &p.id) {
        for k in ["tools", "tasks"] {
            for t in r["inferred"][k].as_array().into_iter().flatten() {
                for f in ["id", "host", "name", "operation"] {
                    names.extend(t[f].as_str().map(String::from));
                }
            }
        }
    }
    names
}

/// The project's domain: the chosen one (true), or the guess (false).
pub fn of(home: &Home, p: &crate::app::Project) -> (&'static Domain, bool) {
    match home.store.get_kv(NS, &p.id).ok().flatten().and_then(|b| String::from_utf8(b).ok()).and_then(|id| get(&id)) {
        Some(d) => (d, true),
        None => (guess(&names_of(home, p)), false),
    }
}

/// The domain of the project opened from `root` (for the command line, which has no project id at hand).
pub fn for_root(home: &Home, root: &str) -> &'static Domain {
    let p = crate::app::projects(home).ok().and_then(|v| v.into_iter().find(|p| p.root == root));
    p.map_or_else(|| guess::<&str>(&[]), |p| of(home, &p).0)
}

pub fn choose(home: &Home, project: &str, id: &str) -> Result<()> {
    if get(id).is_none() {
        bail!("\"{id}\" is not a kind of agent Geometer knows");
    }
    Ok(home.store.put_kv(NS, project, id.as_bytes())?)
}

/// `GET /api/projects/{id}/domain`: the domain to use, whether a person chose it, and the choices.
pub fn view(home: &Home, project: &str) -> Result<J> {
    let p = crate::app::project(home, project)?;
    let (d, chosen) = of(home, &p);
    Ok(json!({"domain": d, "chosen": chosen,
        "choices": all().iter().map(|x| json!({"id": x.id, "label": x.label})).collect::<Vec<_>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(names: &[&str]) -> &'static str {
        &guess(names).id
    }

    #[test]
    fn every_domain_file_is_valid_and_its_rules_use_known_families() {
        let families = [
            "at_most_once_effect",
            "call_bound_approval",
            "argument_allowlist",
            "exclusive_effects",
            "numeric_bound",
            "conservation",
        ];
        assert_eq!(all().len(), 10);
        for d in all() {
            assert!(d.rules.iter().all(|r| families.contains(&r.family.as_str())), "{}", d.id);
            let once = apply(d, "Order o-1 was refunded twice; refund request rr-1 for the customer");
            assert_eq!(apply(d, &once), once, "applying twice changes nothing more ({})", d.id);
        }
    }

    #[test]
    fn the_refund_sample_is_payments_and_the_games_sample_is_games() {
        assert_eq!(
            g(&["refund-agent", "payments", "payments-eu", "mail", "refund", "list_refunds", "refund-one-py"]),
            "payments"
        );
        assert_eq!(g(&["item-restoration-agent", "inventory", "player-mail", "refund", "restore-one-py"]), "games");
    }

    #[test]
    fn openais_airline_demo_is_bookings() {
        let tools = [
            "faq_lookup_tool",
            "get_trip_details",
            "update_seat",
            "flight_status_tool",
            "baggage_tool",
            "get_matching_flights",
            "book_new_flight",
            "assign_special_service_seat",
            "issue_compensation",
            "display_seat_map",
            "cancel_flight",
            "transfer_to_refunds_agent",
            "Refunds and Compensation Agent",
            "Seat and Special Services Agent",
        ];
        assert_eq!(g(&tools), "bookings");
    }

    #[test]
    fn mastras_refund_template_is_payments_or_support_and_nothing_blocks() {
        let tools = [
            "issue_refund",
            "issue_subscription_credit",
            "lookup_order",
            "lookup_customer_refund_history",
            "lookup_subscription",
            "schedule_subscription_cancellation",
            "search_support_knowledge",
            "retrieve-policy",
            "draft-response",
            "request-approval",
        ];
        assert!(["payments", "support"].contains(&g(&tools)));
        assert_eq!(g(&["foo", "bar"]), "generic");
        assert_eq!(g(&[] as &[&str]), "generic");
    }

    #[test]
    fn the_vision_domains_are_guessed_from_plausible_tool_names() {
        assert_eq!(g(&["create_checkout", "add_to_cart", "pay_merchant", "get_mandate"]), "purchasing");
        assert_eq!(g(&["disburse_loan", "get_borrower", "verify_kyc", "schedule_repayment"]), "lending");
        assert_eq!(g(&["open_claim", "assign_adjuster", "pay_settlement", "check_coverage"]), "claims");
        assert_eq!(g(&["run_assay", "move_pipette", "discard_specimen", "start_protocol"]), "lab");
        assert_eq!(g(&["grant_role", "revoke_access", "list_permissions", "offboard_user"]), "access");
    }

    #[test]
    fn the_new_domains_do_not_steal_existing_projects() {
        // Existing ones keep their domain even when a vision word appears once.
        assert_eq!(g(&["issue_refund", "lookup_order", "list_refunds", "send_email", "check_card"]), "payments");
        assert_eq!(
            g(&["lookup_ticket", "draft_reply", "escalate_case", "search_knowledge", "get_access_policy"]),
            "support"
        );
        assert_eq!(g(&["book_new_flight", "update_seat", "cancel_flight", "get_trip_details", "get_role"]), "bookings");
        assert_eq!(g(&["grant_item", "restore_inventory", "get_player", "add_currency", "check_access"]), "games");
        // And the new ones are not pulled away by one payments-style word.
        assert_eq!(g(&["disburse_loan", "get_borrower", "verify_kyc", "get_order"]), "lending");
        assert_eq!(g(&["open_claim", "assign_adjuster", "pay_settlement", "issue_refund"]), "claims");
        assert_eq!(g(&["foo", "bar"]), "generic");
    }

    #[test]
    fn words_change_whole_words_and_keep_capitals() {
        let games = get("games").unwrap();
        assert_eq!(
            apply(games, "Order o-1 was refunded twice (order_id, refund_request)."),
            "Ticket o-1 was restored twice (order_id, refund_request)."
        );
        // Only a record named by its id changes; "the order" in a sentence about ordering keeps its word.
        assert_eq!(
            apply(games, "The order calls went through in the order a, then b."),
            "The order calls went through in the order a, then b."
        );
        assert_eq!(apply(get("payments").unwrap(), "Order o-1 was refunded twice"), "Order o-1 was refunded twice");
    }

    #[test]
    fn the_choice_is_stored_per_project_and_survives_opening_again() {
        let d = tempfile::tempdir().unwrap();
        let home = Home::open(d.path()).unwrap();
        let root = d.path().join("agent");
        std::fs::create_dir_all(&root).unwrap();
        let p = crate::app::open_project(&home, &root, None).unwrap();
        assert_eq!(view(&home, &p.id).unwrap()["chosen"], false);
        choose(&home, &p.id, "games").unwrap();
        crate::app::open_project(&home, &root, None).unwrap();
        let v = view(&home, &p.id).unwrap();
        assert_eq!((v["chosen"].as_bool(), v["domain"]["id"].as_str()), (Some(true), Some("games")));
        assert!(choose(&home, &p.id, "pirates").is_err());
    }
}
