//! geo-gateway: static in-sandbox protocol gateway.
//!
//!   geo-gateway pg --listen 0.0.0.0:5432 --upstream orders-db-upstream:5432 \
//!       --service orders-db --control /run/geo/control.sock \
//!       --session s1 --generation 1 [--buffer 65536]
//!   geo-gateway http --listen 0.0.0.0:80 --admin 127.0.0.1:9901 --service payments \
//!       --mode tool|record|replay [--upstream payments-double:8080] \
//!       [--route "POST /v1/refunds=refund"]... [--route "FOOTPRINT refund=write:order_id"]... \
//!       [--controlled] [--tls-cert leaf.pem --tls-key leaf.key --tls-name host]... \
//!       --control ... --session ... --generation ...
//!   geo-gateway double --listen 0.0.0.0:8080 --account acct-1 [--order o-1=100.00]...
//!   geo-gateway model --listen 0.0.0.0:8080
//!   geo-gateway fetch GET|POST|PUT http://127.0.0.1:9901/__geo/tape   (body from stdin)
//!   geo-gateway relay /run/geo/control.sock

use geo_contracts::{Canon, Id};
use geo_gateway::{control, double, hgw, model, proxy};
use std::sync::{Arc, Mutex};

fn arg(args: &[String], k: &str) -> Option<String> {
    args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned()
}

fn args_of(args: &[String], k: &str) -> Vec<String> {
    args.windows(2).filter(|w| w[0] == k).map(|w| w[1].clone()).collect()
}

/// What every observing gateway kind shares: service id, emitter, trial,
/// faults and (controlled mode) the controller.
type Observing =
    (String, Arc<control::Emitter>, Arc<Mutex<(Id, u64)>>, Arc<control::Faults>, Option<Arc<control::Controller>>);

/// Control channel + emitter shared by every observing gateway kind.
fn observing(
    args: &[String],
    controlled: bool,
    manifest: impl FnOnce(&str) -> geo_contracts::AdapterManifest,
) -> Observing {
    let need = |k: &str| arg(args, k).unwrap_or_else(|| panic!("missing {k}"));
    let service = need("--service");
    let generation: u64 = arg(args, "--generation").and_then(|g| g.parse().ok()).unwrap_or(1);
    let capacity: usize = arg(args, "--buffer").and_then(|b| b.parse().ok()).unwrap_or(65536);
    let trial = Arc::new(Mutex::new((Id::new(format!("gen-{generation}")).unwrap(), generation)));
    let faults = Arc::new(control::Faults::default());
    let (ctl, ctl_rx) = match controlled {
        true => {
            let (c, rx) = control::Controller::new(&service, trial.clone());
            (Some(c), Some(rx))
        }
        false => (None, None),
    };
    let ident = control::Identity {
        session: Id::new(need("--session")).unwrap(),
        trial: trial.clone(),
        faults: faults.clone(),
        ctl: ctl.clone(),
    };
    let (emitter, rx) = control::channel(capacity, faults.clone());
    let lost = emitter.lost.clone();
    let ctl_path = need("--control");
    let (svc, m) = (service.clone(), manifest(&service));
    std::thread::spawn(move || {
        if let Err(e) = control::serve(&ctl_path, svc, ident, rx, lost, m, ctl_rx) {
            eprintln!("geo-gateway: control: {e}");
        }
    });
    (service, Arc::new(emitter), trial, faults, ctl)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let r = match args.get(1).map(String::as_str) {
        Some("pg") => {
            let need = |k: &str| arg(&args, k).unwrap_or_else(|| panic!("missing {k}"));
            let (service, emitter, trial, faults, _) = observing(&args, false, control::manifest);
            proxy::run(
                proxy::Config { listen: need("--listen"), upstream: need("--upstream"), service },
                emitter,
                trial,
                faults,
            )
        }
        Some("http") => {
            let need = |k: &str| arg(&args, k).unwrap_or_else(|| panic!("missing {k}"));
            let mode = match arg(&args, "--mode").as_deref() {
                Some("record") => hgw::Mode::Record,
                Some("replay") => hgw::Mode::Replay,
                _ => hgw::Mode::Tool,
            };
            let routes = args_of(&args, "--route")
                .iter()
                .filter_map(|r| {
                    let (lhs, op) = r.split_once('=')?;
                    let (m, p) = lhs.split_once(' ')?;
                    // `MCP <tool>=operation` maps an MCP tool name.
                    Some(hgw::Route { method: m.into(), path: p.into(), operation: op.into() })
                })
                .collect();
            // Controlled mode holds tool calls only; model endpoints pass through.
            let controlled = args.iter().any(|a| a == "--controlled") && mode == hgw::Mode::Tool;
            let (service, emitter, trial, faults, ctl) = observing(&args, controlled, |s| {
                let m = hgw::manifest(s, &mode);
                if controlled { hgw::controlled_manifest(m) } else { m }
            });
            let cfg = hgw::Config {
                listen: need("--listen"),
                admin: arg(&args, "--admin").unwrap_or_else(|| "127.0.0.1:9901".into()),
                upstream: arg(&args, "--upstream"),
                service,
                mode,
                routes,
                guard: args_of(&args, "--guard-rule")
                    .iter()
                    .filter_map(|r| geo_contracts::RuleVersion::decode(r.as_bytes()).ok())
                    // A rule whose digest does not match its meaning is refused.
                    .filter(|r| geo_rules::binding::verify(r).is_ok())
                    .collect(),
                guard_mode: arg(&args, "--guard-mode").unwrap_or_else(|| "shadow".into()),
            };
            let gw = match ctl {
                Some(c) => hgw::Gateway::controlled(cfg, emitter, trial, faults, c),
                None => hgw::Gateway::new(cfg, emitter, trial, faults),
            };
            // ADR-0052 Slice 16a: register static pass-through hop addresses (`--hop guard@172.20.0.5`).
            for h in args_of(&args, "--hop") {
                let (name, peer) = h.rsplit_once('@').unwrap_or(("hop", h.as_str()));
                if !peer.is_empty() {
                    gw.add_hop(name, peer);
                }
            }
            // R11: terminate TLS with the leaf certificate the host placed here (never the CA key).
            if let Some(cert) = arg(&args, "--tls-cert") {
                let key = need("--tls-key");
                match geo_gateway::tls::Acceptor::from_files(&cert, &key, args_of(&args, "--tls-name")) {
                    Ok(a) => gw.set_tls(Arc::new(a)),
                    Err(e) => {
                        eprintln!("geo-gateway: tls: {e}");
                        std::process::exit(2);
                    }
                }
            }
            gw.run()
        }
        Some("double") => {
            let orders = args_of(&args, "--order")
                .iter()
                .filter_map(|o| o.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())))
                .collect();
            double::run(double::Config {
                listen: arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8080".into()),
                account: arg(&args, "--account").unwrap_or_else(|| "acct-1".into()),
                orders,
            })
        }
        Some("model") => model::run(&arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8080".into())),
        Some("fetch") => {
            let method = args.get(2).cloned().unwrap_or_else(|| "GET".into());
            let url = args.get(3).cloned().unwrap_or_default();
            let mut body = vec![];
            if method != "GET" {
                use std::io::Read;
                let _ = std::io::stdin().read_to_end(&mut body);
            }
            match hgw::fetch_cli(&method, &url, body) {
                Ok(r) => {
                    use std::io::Write;
                    let _ = std::io::stdout().write_all(&r.body);
                    if r.status >= 400 {
                        eprintln!("geo-gateway: fetch: status {}", r.status);
                        std::process::exit(1);
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        Some("fetch-batch") => {
            use std::io::{Read, Write};
            let mut input = vec![];
            let _ = std::io::stdin().read_to_end(&mut input);
            hgw::fetch_batch(&input).and_then(|out| std::io::stdout().write_all(&out))
        }
        // A long-running no-op: the workload driver container's main process
        // (the image is FROM scratch; there is no shell or sleep).
        Some("idle") => loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        },
        Some("relay") => control::relay(args.get(2).map(String::as_str).unwrap_or("/run/geo/control.sock")),
        _ => {
            eprintln!("usage: geo-gateway pg ... | geo-gateway relay <socket>");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("geo-gateway: {e}");
        std::process::exit(1);
    }
}
