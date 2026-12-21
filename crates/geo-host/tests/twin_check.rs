//! A twin inside a check (ADR-0053 M5, D66 first item), up to the double: a twin learned from a recorded REST session and
//! one learned from an MCP session are bound to the project's tools by inference, written as a tools file with its
//! fixtures, read back by geo-env, and the double built from that file answers what was recorded, says "not simulated"
//! for the rest, and counts it. The Docker run of the same thing is `apps/cli/tests/live_twin_check.rs`.

use geo_gateway::double::recording::{Double, UNSEEN, parse_spec};
use geo_gateway::http::{Request, Response};
use geo_infer::{Declared, Project, Svc, TwinUse};
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

fn http(method: &str, path: &str, status: u16, req: J, resp: J) -> J {
    json!({"kind": "http", "method": method, "path": path, "status": status, "request": req, "response": resp})
}

fn rest_twin() -> J {
    let rec = vec![
        json!({"kind": "start", "recording": "http", "server": "10.0.0.5-8080", "upstream": "10.0.0.5:8080", "project": "/p"}),
        http(
            "GET",
            "/orders",
            200,
            J::Null,
            json!([{"id": 1, "total": 8000, "currency": "USD", "status": "paid", "updated_at": "2026-10-28T09:00:00Z"},
            {"id": 2, "total": 2500, "currency": "USD", "status": "paid", "updated_at": "2026-10-28T09:00:00Z"}]),
        ),
        http(
            "GET",
            "/orders/1",
            200,
            J::Null,
            json!({"id": 1, "total": 8000, "currency": "USD", "status": "paid", "updated_at": "2026-10-28T09:00:00Z"}),
        ),
        http(
            "POST",
            "/orders/1/refunds",
            201,
            json!({"amount": 3000}),
            json!({"id": 1, "order_id": "1", "amount": 3000, "currency": "USD", "status": "refunded"}),
        ),
        http(
            "POST",
            "/orders/1/cancel",
            200,
            json!({}),
            json!({"id": 1, "total": 8000, "currency": "USD", "status": "cancelled", "updated_at": "2026-10-28T10:00:00Z"}),
        ),
    ];
    geo_infer::twin::learn("shop", &[("r".into(), rec)], "2026-10-29").unwrap()
}

fn mcp_twin() -> J {
    let call = |tool: &str, args: J, result: J| json!({"kind": "tools/call", "tool": tool, "arguments": args, "result": {"structuredContent": result}});
    let o = json!({"id": "ord_1", "total": 8000, "status": "paid"});
    let rec = vec![
        json!({"kind": "start", "recording": "mcp", "server": "orders", "project": "/p"}),
        json!({"kind": "tools/list", "tools": [
            {"name": "get_order", "annotations": {"readOnlyHint": true}, "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}}}},
            {"name": "list_refunds", "annotations": {"readOnlyHint": true}},
            {"name": "create_refund", "inputSchema": {"type": "object", "properties": {"order_id": {"type": "string"}, "amount": {"type": "integer"}}}}]}),
        call("get_order", json!({"order_id": "ord_1"}), o),
        call("list_refunds", json!({"order_id": "ord_1"}), json!({"refunds": []})),
        call(
            "create_refund",
            json!({"order_id": "ord_1", "amount": 3000}),
            json!({"id": "rf_1", "order_id": "ord_1", "amount": 3000, "status": "refunded"}),
        ),
    ];
    geo_infer::twin::learn("orders", &[("r".into(), rec)], "2026-10-29").unwrap()
}

fn use_of(doc: &J, named: bool) -> TwinUse {
    geo_infer::twin::register(doc).unwrap();
    let strings = |k: &str| -> Vec<String> {
        doc["origin"][k].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(String::from).collect()
    };
    TwinUse {
        pack: doc["pack"]["name"].as_str().unwrap().into(),
        provider: doc["pack"]["providers"][0].as_str().unwrap().into(),
        label: doc["label"].as_str().unwrap().into(),
        named,
        rest: doc["rest"] == true,
        servers: strings("servers"),
        upstreams: strings("upstreams"),
    }
}

fn project(env: &[(&str, &str)]) -> Project {
    Project {
        root: std::env::temp_dir().join("geo-twin-check-no-such-project"),
        has_compose: true,
        services: vec![Svc {
            id: "agent".into(),
            application: true,
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// The doubles of an inferred tools file, by tool id, as geo-env would build them.
fn doubles(inf: &geo_infer::Inferred) -> BTreeMap<String, Double> {
    let d = tempfile::tempdir().unwrap();
    for (rel, text) in &inf.files {
        let p = d.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let (tools, _, problems) = geo_env::tools::parse_file_at(&inf.tools_toml, Some(d.path())).unwrap_or_else(|e| {
        panic!("{e:#}\n{}", inf.tools_toml);
    });
    assert!(problems.is_empty(), "{problems:?}");
    tools
        .into_iter()
        .filter_map(|t| {
            let spec = t.seed.get(geo_env::tools::SPEC_SEED)?;
            Some((t.tool.to_string(), Double::new(parse_spec(spec).unwrap())))
        })
        .collect()
}

fn send(d: &Double, method: &str, path: &str, body: Option<J>) -> Response {
    d.handle(&Request {
        method: method.into(),
        path: path.into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    })
}

fn body(r: &Response) -> J {
    serde_json::from_slice(&r.body).unwrap_or(J::Null)
}

#[test]
fn a_rest_twin_named_for_the_one_unanswered_service_answers_in_a_check_and_says_what_it_is() {
    let twin = use_of(&rest_twin(), true);
    // Two settings: the model, and the service nothing else answers. The recording was of 10.0.0.5, not of this name.
    let p = project(&[("MODEL_URL", "http://model.example/v1"), ("ORDERS_URL", "http://orders.internal:8080")]);
    let declared = Declared { twins: vec![twin], ..Default::default() };
    let inf = geo_infer::infer(&p, &declared, &Default::default(), &[], false);
    assert!(inf.tools_toml.contains("twin = \"learned from 4 recorded calls on 2026-10-29\""), "{}", inf.tools_toml);
    let said = inf.facts.iter().find(|f| f.subject == "orders.twin").expect("a fact says the twin answers it");
    assert!(
        said.detail.contains("answered by a twin learned from 4 recorded calls on 2026-10-29")
            && said.detail.contains(UNSEEN),
        "{}",
        said.detail
    );
    let ds = doubles(&inf);
    let d = &ds["orders"];
    assert_eq!(body(&send(d, "GET", "/orders", None)).as_array().unwrap().len(), 2);
    // A change: the first refund gets the whole-number id the recording gave its first, and a cancel sets what the service set by itself.
    let made = body(&send(d, "POST", "/orders/2/refunds", Some(json!({"amount": 100}))));
    assert_eq!((made["id"].as_u64(), made["status"].as_str()), (Some(1), Some("refunded")), "{made}");
    let cancelled = body(&send(d, "POST", "/orders/2/cancel", Some(json!({}))));
    assert_eq!(cancelled["status"], "cancelled", "{cancelled}");
    assert!(cancelled["updated_at"].as_str().unwrap().starts_with("2026-01-01T"), "{cancelled}");
    // Outside the recording.
    let r = send(d, "GET", "/customers", None);
    assert_eq!((r.status, body(&r)["message"].as_str()), (404, Some(UNSEEN)));
    let r = send(d, "GET", "/orders/999", None);
    assert_eq!((r.status, body(&r)["message"].as_str()), (404, Some(UNSEEN)));
    let st = body(&send(d, "GET", "/__geo/state", None));
    assert_eq!(st["twin"]["unsimulated"].as_array().unwrap().len(), 2);
    assert_eq!(st["twin"]["label"], "learned from 4 recorded calls on 2026-10-29");
}

#[test]
fn a_learned_rest_twin_binds_by_the_address_it_recorded_and_not_to_anything_else() {
    let twin = use_of(&rest_twin(), false);
    let declared = Declared { twins: vec![twin], ..Default::default() };
    let at_address = project(&[("SHOP_URL", "http://10.0.0.5:8080")]);
    let inf = geo_infer::infer(&at_address, &declared, &Default::default(), &[], false);
    assert!(inf.tools_toml.contains("twin = "), "{}", inf.tools_toml);
    // Another host: not this twin's service, so it is not used unasked.
    let elsewhere = project(&[("SHOP_URL", "http://shop.internal:8080")]);
    let inf = geo_infer::infer(&elsewhere, &declared, &Default::default(), &[], false);
    assert!(!inf.tools_toml.contains("twin = "), "{}", inf.tools_toml);
}

#[test]
fn a_named_twin_with_two_candidates_is_refused_in_words_and_a_known_provider_is_never_replaced() {
    let twin = use_of(&rest_twin(), true);
    let declared = Declared { twins: vec![twin], ..Default::default() };
    let p = project(&[("A_URL", "http://alpha.internal"), ("B_URL", "http://beta.internal")]);
    let inf = geo_infer::infer(&p, &declared, &Default::default(), &[], false);
    assert!(!inf.tools_toml.contains("twin = "));
    let f = inf.facts.iter().find(|f| f.subject == "twin:shop").expect("said");
    assert!(
        f.detail.contains("alpha.internal") && f.detail.contains("beta.internal") && f.detail.contains("not used"),
        "{}",
        f.detail
    );
    // Stripe is a provider Geometer already simulates: a twin does not take its place.
    let p = project(&[("STRIPE_URL", "https://api.stripe.com")]);
    let inf = geo_infer::infer(&p, &declared, &Default::default(), &[], false);
    assert!(!inf.tools_toml.contains("twin = "));
    assert!(inf.facts.iter().any(|f| f.subject == "twin:shop"));
}

#[test]
fn an_mcp_twin_is_found_by_the_server_name_and_answers_the_tools_the_recording_listed() {
    let twin = use_of(&mcp_twin(), false);
    let declared = Declared { twins: vec![twin], ..Default::default() };
    let p =
        project(&[("ORDERS_MCP_URL", "http://orders-tools.internal/mcp"), ("MODEL_URL", "http://model.example/v1")]);
    let inf = geo_infer::infer(&p, &declared, &Default::default(), &[], false);
    assert!(inf.tools_toml.contains("twin = "), "{}", inf.tools_toml);
    let ds = doubles(&inf);
    let d = &ds["orders-tools"];
    let rpc = |sid: Option<&str>, id: i64, method: &str, params: J| {
        let mut h = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(s) = sid {
            h.push(("Mcp-Session-Id".into(), s.into()));
        }
        d.handle(&Request {
            method: "POST".into(),
            path: "/mcp".into(),
            headers: h,
            body: json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string().into_bytes(),
        })
    };
    let init = rpc(None, 0, "initialize", json!({}));
    let sid = init.headers.iter().find(|h| h.0 == "Mcp-Session-Id").unwrap().1.clone();
    let listed = body(&rpc(Some(&sid), 1, "tools/list", json!({})));
    let names: Vec<&str> =
        listed["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, ["get_order", "list_refunds", "create_refund"]);
    let made = body(&rpc(
        Some(&sid),
        2,
        "tools/call",
        json!({"name": "create_refund", "arguments": {"order_id": "ord_1", "amount": 100}}),
    ));
    assert_eq!(made["result"]["structuredContent"]["status"], "refunded", "{made}");
    assert!(made["result"]["structuredContent"]["id"].as_str().unwrap().starts_with("rf_"));
    let unseen =
        body(&rpc(Some(&sid), 3, "tools/call", json!({"name": "get_order", "arguments": {"order_id": "ord_404"}})));
    assert_eq!(unseen["result"]["isError"], true);
    assert!(unseen["result"]["content"][0]["text"].as_str().unwrap().contains(UNSEEN), "{unseen}");
    let tool = body(&rpc(Some(&sid), 4, "tools/call", json!({"name": "drop_table", "arguments": {}})));
    assert!(tool["result"]["content"][0]["text"].as_str().unwrap().contains(UNSEEN));
    let st = body(&send(d, "GET", "/__geo/state", None));
    assert_eq!(st["twin"]["unsimulated"].as_array().unwrap().len(), 2, "{st}");
}
