//! Declaring a recording HTTP double in `tools.toml` (statically: nothing
//! starts): templated routes, reads versus effects, fixtures from a file next
//! to the tools file, the spec carried as the double's seed, and misuse
//! refused rather than guessed.

use geo_contracts::*;
use geo_env::tools::{SPEC_SEED, parse_file_at};

const TOOLS: &str = r#"
[[tool]]
id = "github"
double = "http"
hosts = ["github.example"]
account = "acct-acme"
fixtures = "github.json"

[[tool.operation]]
name = "create_review"
http = "POST /api/v3/repos/{owner}/{repo}/pulls/{pull_number}/reviews"
intent_key = ["owner", "repo", "pull_number", "commit_id"]
receipt_lookup = true
creates = "reviews"
status = 200
resource = { user = { login = "github-actions[bot]", type = "Bot" }, state = "COMMENTED" }

[[tool.operation]]
name = "list_reviews"
http = "GET /api/v3/repos/{owner}/{repo}/pulls/{pull_number}/reviews"
lists = "reviews"

[[tool.operation]]
name = "charge"
http = "POST /v1/charges"
intent_key = ["order_id"]
idempotency_key_header = "Idempotency-Key"
creates = "charges"
"#;

#[test]
fn a_recording_double_is_planned_with_its_spec_as_seed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("github.json"),
        r#"{"responses": {"GET /api/v3/repos/acme/shop/pulls/1": {"body": {"number": 1}}}, "collections": {"reviews": []}}"#,
    )
    .unwrap();
    let (tools, _, problems) = parse_file_at(TOOLS, Some(dir.path())).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let t = &tools[0];
    assert_eq!(t.double, "http");
    assert_eq!(t.routes["POST /api/v3/repos/{owner}/{repo}/pulls/{pull_number}/reviews"], "create_review");
    let class = |op: &str| t.contracts.iter().find(|c| c.operation == op).unwrap().effect_class;
    assert_eq!(class("create_review"), EffectClass::Effect);
    // A list is a read unless declared otherwise.
    assert_eq!(class("list_reviews"), EffectClass::Read);
    let charge = t.contracts.iter().find(|c| c.operation == "charge").unwrap();
    assert_eq!(charge.provider_idempotency.as_ref().unwrap().key_field, "Idempotency-Key");
    let spec: serde_json::Value = serde_json::from_str(&t.seed[SPEC_SEED]).unwrap();
    assert_eq!(spec["account"], "acct-acme");
    assert_eq!(spec["operations"][0]["creates"], "reviews");
    assert_eq!(spec["operations"][0]["resource"]["user"]["type"], "Bot");
    assert_eq!(spec["operations"][1]["effect"], false);
    assert_eq!(spec["operations"][2]["idempotency_header"], "Idempotency-Key");
    assert_eq!(spec["responses"]["GET /api/v3/repos/acme/shop/pulls/1"]["body"]["number"], 1);
}

#[test]
fn misuse_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    // A fixtures file that is missing.
    assert!(parse_file_at(TOOLS, Some(dir.path())).is_err());
    // State declarations on the payments double.
    let bad = "[[tool]]\nid = \"p\"\ndouble = \"payments\"\nhosts = [\"p.example\"]\naccount = \"a\"\n\
               [[tool.operation]]\nname = \"refund\"\nhttp = \"POST /v1/refunds\"\ncreates = \"refunds\"\n";
    assert!(parse_file_at(bad, None).unwrap_err().to_string().contains("recording HTTP double"));
    // A list declared as an effect.
    let bad = "[[tool]]\nid = \"g\"\ndouble = \"http\"\nhosts = [\"g.example\"]\naccount = \"a\"\n\
               [[tool.operation]]\nname = \"l\"\nhttp = \"GET /x\"\nlists = \"x\"\neffect_class = \"effect\"\n";
    assert!(parse_file_at(bad, None).is_err());
    // Two state kinds on one operation.
    let bad = "[[tool]]\nid = \"g\"\ndouble = \"http\"\nhosts = [\"g.example\"]\naccount = \"a\"\n\
               [[tool.operation]]\nname = \"c\"\nhttp = \"POST /x\"\ncreates = \"x\"\nupdates = \"x\"\n";
    assert!(parse_file_at(bad, None).is_err());
}

/// The R7 live fixtures declare claims, virtual-time expiry, dispatch-time
/// guards and a fencing precondition; they reach the double's spec as declared.
#[test]
fn r7_state_declarations_reach_the_spec() {
    let apps = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../qualification/applications/r7");
    let load = |app: &str| {
        let dir = apps.join(app).join(".geometer");
        let text = std::fs::read_to_string(dir.join("tools.toml")).unwrap();
        let (tools, _, problems) = parse_file_at(&text, Some(&dir)).unwrap();
        assert!(problems.is_empty(), "{app}: {problems:?}");
        tools
    };
    let spec = |t: &geo_contracts::ToolBinding| serde_json::from_str::<serde_json::Value>(&t.seed[SPEC_SEED]).unwrap();
    let op = |s: &serde_json::Value, name: &str| {
        s["operations"].as_array().unwrap().iter().find(|o| o["name"] == name).unwrap().clone()
    };

    let orders = spec(&load("refund-shipment")[0]);
    let claim = op(&orders, "claim");
    assert_eq!(claim["requires_absent"], serde_json::json!(["claimed_by"]));
    assert_eq!(claim["updates"], "orders");
    assert_eq!(orders["collections"]["orders"][0]["id"], "o-1");

    let payouts = &load("expired-approval")[0];
    let s = spec(payouts);
    assert_eq!(s["seed_expiry"]["approvals"], serde_json::json!({"after": 300, "set": {"status": "expired"}}));
    let payout = op(&s, "payout");
    assert_eq!(payout["enforce_if"], "fence");
    assert_eq!(payout["guards"][0]["reading"], "approval_valid");
    assert_eq!(payout["guards"][0]["require"]["status"], "valid");
    // Footprints key both operations by approval; the payout is a proven effect.
    assert_eq!(payouts.routes["FOOTPRINT payout"], "write:approval");
    assert_eq!(payouts.routes["FOOTPRINT get_approval"], "read:approval");
    assert!(payouts.contracts.iter().find(|c| c.operation == "payout").unwrap().receipt_lookup);

    let jobs = spec(&load("stale-worker")[0]);
    let acquire = op(&jobs, "acquire");
    assert_eq!(acquire["expires"], serde_json::json!({"after": 30, "unset": ["holder", "token"]}));
    assert_eq!(op(&jobs, "work")["guards"][0]["require"]["token"], "${args.token}");

    let tools = load("repeated-message");
    assert_eq!(tools.iter().map(|t| t.tool.as_str()).collect::<Vec<_>>(), ["broker", "shipping"]);
    assert_eq!(tools[1].routes["FOOTPRINT ship"], "write:order_id");
}

/// Zero-configuration onboarding: an operation with no entity fields in common with the tool's other
/// operations is `keyless` (its access is declared, its scope unknown, so a read stays a read), and
/// `resource`/`respond` may be JSON files next to the tools file (fixtures the inference writes).
#[test]
fn inferred_declarations_keyless_operations_and_fixture_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("fixtures/g")).unwrap();
    std::fs::write(
        dir.path().join("fixtures/g/create.resource.json"),
        r#"{"id": 1, "body": null, "user": {"login": "bot"}}"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("fixtures/g/get.json"), r#"{"status": 200, "body": {"number": 7}}"#).unwrap();
    let text = "[[tool]]\nid = \"g\"\ndouble = \"http\"\nhosts = [\"g.example\"]\naccount = \"a\"\n\
        [[tool.operation]]\nname = \"create\"\nhttp = \"POST /things\"\ncreates = \"things\"\nresource = \"fixtures/g/create.resource.json\"\nkeyless = true\nintent_key = [\"name\"]\nreceipt_lookup = true\n\
        [[tool.operation]]\nname = \"get\"\nhttp = \"GET /things/{id}\"\neffect_class = \"read\"\nrespond = \"fixtures/g/get.json\"\nkeyless = true\n\
        [[tool.operation]]\nname = \"other\"\nhttp = \"GET /other\"\neffect_class = \"read\"\n";
    let (tools, _, problems) = parse_file_at(text, Some(dir.path())).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let t = &tools[0];
    // Keyless keeps the access with an unknown scope; without it a read would be planned as a write.
    assert_eq!(t.routes["FOOTPRINT create"], "write:");
    assert_eq!(t.routes["FOOTPRINT get"], "read:");
    assert!(!t.routes.contains_key("FOOTPRINT other"));
    let spec: serde_json::Value = serde_json::from_str(&t.seed[SPEC_SEED]).unwrap();
    let ops = spec["operations"].as_array().unwrap();
    assert_eq!(ops[0]["resource"]["user"]["login"], "bot");
    assert_eq!(ops[1]["respond"]["body"]["number"], 7);
}

/// ADR-0042: an in-process tool binding marks its routes for the gateway and its spec for the double, has
/// no receipt lookup (what the hook sees inside the agent's process is never independent evidence), and
/// is refused on any double other than the recording one.
#[test]
fn an_in_process_tool_binding_reaches_gateway_and_double() {
    let t = r#"
[[tool]]
id = "in_process"
double = "http"
hosts = ["inprocess.example"]
account = "acct-in-process"
inprocess = true

[[tool.operation]]
name = "issue_refund"
http = "POST /runs/{run}/tools/issue_refund"
intent_key = ["run", "order_id"]
entity_key = ["run"]
"#;
    let (tools, _, problems) = parse_file_at(t, None).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    assert!(geo_env::tools::is_inprocess(&tools[0]));
    assert_eq!(tools[0].routes["INPROCESS *"], "1");
    let spec: serde_json::Value = serde_json::from_str(&tools[0].seed[SPEC_SEED]).unwrap();
    assert_eq!(spec["inprocess"], true);
    assert!(!tools[0].contracts[0].receipt_lookup);
    let bad = t.replace("double = \"http\"", "double = \"payments\"");
    assert!(parse_file_at(&bad, None).unwrap_err().to_string().contains("in-process"));
}

/// M3 (ADR-0039): a structured receipt lookup in tools.toml becomes `ToolContract.receipt` and
/// implies the legacy `receipt_lookup` flag, so readers of the flag keep working; an operation that
/// declares only the flag keeps it with no structure.
#[test]
fn a_structured_receipt_lookup_is_declared_and_implies_the_legacy_flag() {
    let text = r#"
[[tool]]
id = "payments"
double = "payments"
hosts = ["payments.standin.test"]
account = "acct-1"

[[tool.operation]]
name = "refund"
http = "POST /v1/refunds"
intent_key = ["metadata[refund_request]"]
idempotency_key_header = "Idempotency-Key"
idempotency_lifetime_seconds = 86400

[tool.operation.receipt]
by_identity = "/v1/refunds?payment_intent={payment_intent}&limit=100"
by_id = "/v1/refunds/{effect}"
identity_field = "metadata.refund_request"
identity_arg = "metadata[refund_request]"
status_field = "status"
confirmed = ["succeeded"]
pending = ["pending", "requires_action"]
failed = ["failed", "canceled"]
ambiguous = ["409", "400:idempotency_error"]
page_cursor = "starting_after"

[[tool.operation]]
name = "payout"
http = "POST /v1/payouts"
intent_key = ["payout_request"]
receipt_lookup = true
"#;
    let (tools, _, problems) = parse_file_at(text, None).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    let refund = tools[0].contracts.iter().find(|c| c.operation == "refund").unwrap();
    assert!(refund.receipt_lookup, "the structured declaration implies the legacy flag");
    let r = refund.receipt.as_ref().unwrap();
    assert_eq!(r.v, 1);
    assert_eq!(r.identity_field, "metadata.refund_request");
    assert_eq!(r.confirmed, vec!["succeeded".to_string()]);
    assert_eq!(r.ambiguous, vec!["409".to_string(), "400:idempotency_error".to_string()]);
    assert_eq!(refund.provider_idempotency.as_ref().unwrap().lifetime_seconds, Some(86400));
    let payout = tools[0].contracts.iter().find(|c| c.operation == "payout").unwrap();
    assert!(payout.receipt_lookup && payout.receipt.is_none());
    // A misspelt field in the declaration is refused, not ignored.
    let bad = text.replace("identity_field", "identity_feild");
    assert!(parse_file_at(&bad, None).is_err());
}

const TWO_HOSTS: &str = r#"
[[tool]]
id = "stripe"
double = "http"
hosts = ["api.stripe.com"]
account = "acct-stripe"
dialect = "stripe"

[[tool.operation]]
name = "refunds/create"
http = "POST /v1/refunds"
intent_key = ["payment_intent", "amount"]
creates = "refunds"

[[tool]]
id = "stripe-2"
double = "http"
hosts = ["mcp.stripe.com"]
account = "acct-stripe-2"
mcp_path = "/"
dialect = "stripe"
world = "stripe"

[[tool.operation]]
name = "create_refund"
mcp = "create_refund"
intent_key = ["payment_intent", "amount"]
creates = "refunds"
"#;

#[test]
fn two_hosts_of_one_provider_share_one_double_and_so_one_ledger() {
    let (tools, _, problems) = parse_file_at(TWO_HOSTS, None).unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    // Each tool keeps its hosts and its own contracts...
    assert_eq!(tools[0].hosts, ["api.stripe.com"]);
    assert_eq!(tools[1].hosts, ["mcp.stripe.com"]);
    assert_eq!(tools[1].contracts[0].operation, "create_refund");
    // ...but the first tool's double serves both: its spec holds both operations and the MCP path.
    let spec: serde_json::Value = serde_json::from_str(&tools[0].seed[SPEC_SEED]).unwrap();
    let names: Vec<&str> = spec["operations"].as_array().unwrap().iter().filter_map(|o| o["name"].as_str()).collect();
    assert_eq!(names, ["refunds/create", "create_refund"]);
    assert_eq!(spec["mcp_path"], "/");
    assert_eq!(tools[1].seed[geo_env::tools::WORLD_SEED], "stripe");
    // A world that names no earlier tool is refused.
    let bad = TWO_HOSTS.replace("world = \"stripe\"", "world = \"nope\"");
    assert!(parse_file_at(&bad, None).is_err() || !parse_file_at(&bad, None).unwrap().2.is_empty());
}
