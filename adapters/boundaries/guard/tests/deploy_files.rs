//! Slice 2 of ADR-0052: the files in deploy/ are checked without a cluster. This is a structural check of what
//! the spec promises (one replica, Recreate, probes on the health port, non-root and read-only, secrets by
//! reference, the network rules); `tools/guard_k8s_check.sh` additionally validates the same files against the
//! Kubernetes schemas with kubeconform (a Docker image) when Docker is there.

use serde_yaml_ng::Value;
use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../deploy")
}

fn docs(rel: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    serde_yaml_ng::Deserializer::from_str(&text)
        .map(|d| <Value as serde::Deserialize>::deserialize(d).unwrap_or_else(|e| panic!("{rel}: {e}")))
        .filter(|v| !v.is_null())
        .collect()
}

fn k8s_all() -> Vec<(String, Value)> {
    let mut out = vec![];
    for f in [
        "namespace.yaml",
        "configmap.yaml",
        "pvc.yaml",
        "deployment.yaml",
        "service.yaml",
        "pdb.yaml",
        "networkpolicy.yaml",
        "examples/agent-no-egress.yaml",
    ] {
        for d in docs(&format!("k8s/{f}")) {
            out.push((f.to_string(), d));
        }
    }
    out
}

fn kind<'a>(all: &'a [(String, Value)], k: &str) -> Vec<&'a Value> {
    all.iter().filter(|(_, v)| v["kind"].as_str() == Some(k)).map(|(_, v)| v).collect()
}

#[test]
fn kustomization_lists_every_resource_and_nothing_else() {
    let k = &docs("k8s/kustomization.yaml")[0];
    let listed: Vec<&str> = k["resources"].as_sequence().unwrap().iter().filter_map(|v| v.as_str()).collect();
    for f in [
        "namespace.yaml",
        "configmap.yaml",
        "pvc.yaml",
        "deployment.yaml",
        "service.yaml",
        "pdb.yaml",
        "networkpolicy.yaml",
    ] {
        assert!(listed.contains(&f), "{f} is not in kustomization.yaml");
        assert!(root().join("k8s").join(f).exists());
    }
    assert!(!listed.iter().any(|f| f.contains("examples")), "the no-egress example must not be applied by default");
}

#[test]
fn deployment_is_one_replica_recreate_with_probes_and_a_locked_down_container() {
    let all = k8s_all();
    let dep = kind(&all, "Deployment")[0];
    assert_eq!(dep["spec"]["replicas"].as_i64(), Some(1));
    assert_eq!(dep["spec"]["strategy"]["type"].as_str(), Some("Recreate"));
    let pod = &dep["spec"]["template"]["spec"];
    assert_eq!(pod["securityContext"]["runAsNonRoot"].as_bool(), Some(true));
    assert!(pod["terminationGracePeriodSeconds"].as_i64().unwrap() >= 30);
    let c = &pod["containers"][0];
    assert_eq!(c["securityContext"]["readOnlyRootFilesystem"].as_bool(), Some(true));
    assert_eq!(c["securityContext"]["allowPrivilegeEscalation"].as_bool(), Some(false));
    assert_eq!(c["securityContext"]["capabilities"]["drop"][0].as_str(), Some("ALL"));
    assert_eq!(c["readinessProbe"]["httpGet"]["path"].as_str(), Some("/readyz"));
    assert_eq!(c["startupProbe"]["httpGet"]["path"].as_str(), Some("/readyz"));
    assert_eq!(c["livenessProbe"]["httpGet"]["path"].as_str(), Some("/healthz"));
    for p in ["readinessProbe", "startupProbe", "livenessProbe"] {
        assert_eq!(c[p]["httpGet"]["port"].as_str(), Some("health"), "{p} must use the health port");
    }
    // The secret comes from a Secret reference, never a literal value.
    let env = c["env"].as_sequence().unwrap();
    let key = env.iter().find(|e| e["name"].as_str() == Some("PROVIDER_API_KEY")).unwrap();
    assert!(key.get("value").is_none());
    assert!(key["valueFrom"]["secretKeyRef"]["name"].is_string());
    // The root is read-only, so the only writable path is the volume.
    let mounts: Vec<&Value> = c["volumeMounts"].as_sequence().unwrap().iter().collect();
    let writable: Vec<&str> = mounts
        .iter()
        .filter(|m| m["readOnly"].as_bool() != Some(true))
        .map(|m| m["mountPath"].as_str().unwrap())
        .collect();
    assert_eq!(writable, ["/var/lib/geo-guard"]);
    // The named ports exist.
    let ports: Vec<&str> = c["ports"].as_sequence().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    for n in ["proxy", "health", "admin"] {
        assert!(ports.contains(&n));
    }
    // The state is on a ReadWriteOnce claim.
    let pvc = kind(&all, "PersistentVolumeClaim")[0];
    assert_eq!(pvc["spec"]["accessModes"][0].as_str(), Some("ReadWriteOnce"));
    assert_eq!(pvc["metadata"]["name"], pod["volumes"][2]["persistentVolumeClaim"]["claimName"]);
    // The TLS certificate and key come from a Secret, mounted read-only at a path of their own.
    let tls = pod["volumes"].as_sequence().unwrap().iter().find(|v| v["name"].as_str() == Some("tls")).unwrap();
    assert_eq!(tls["secret"]["secretName"].as_str(), Some("geo-guard-tls"));
    let m = mounts.iter().find(|m| m["name"].as_str() == Some("tls")).unwrap();
    assert_eq!(m["mountPath"].as_str(), Some("/etc/geo-guard-tls"));
    assert_eq!(m["readOnly"].as_bool(), Some(true));
}

#[test]
fn services_separate_the_proxy_from_admin_and_select_the_pod() {
    let all = k8s_all();
    let dep = kind(&all, "Deployment")[0];
    let labels = &dep["spec"]["template"]["metadata"]["labels"];
    let svcs = kind(&all, "Service");
    assert_eq!(svcs.len(), 2);
    let ports: Vec<i64> = svcs.iter().map(|s| s["spec"]["ports"][0]["port"].as_i64().unwrap()).collect();
    assert_eq!(ports, [8080, 8082]);
    for s in svcs {
        assert_eq!(s["spec"]["type"].as_str(), Some("ClusterIP"));
        assert_eq!(&s["spec"]["selector"]["app.kubernetes.io/name"], &labels["app.kubernetes.io/name"]);
    }
    assert_eq!(kind(&all, "PodDisruptionBudget").len(), 1);
}

#[test]
fn network_policy_limits_ingress_and_egress() {
    let all = k8s_all();
    let np =
        all.iter().find(|(f, v)| f == "networkpolicy.yaml" && v["kind"].as_str() == Some("NetworkPolicy")).unwrap();
    let np = &np.1;
    let ingress = np["spec"]["ingress"].as_sequence().unwrap();
    let port_of = |r: &Value| r["ports"][0]["port"].as_i64().unwrap();
    let proxy = ingress.iter().find(|r| port_of(r) == 8080).unwrap();
    assert_eq!(proxy["from"][0]["podSelector"]["matchLabels"]["geo-guard/agent"].as_str(), Some("true"));
    let admin = ingress.iter().find(|r| port_of(r) == 8082).unwrap();
    assert_eq!(admin["from"][0]["namespaceSelector"]["matchLabels"]["geo-guard/operators"].as_str(), Some("true"));
    // No ingress rule opens the proxy or admin port to everyone.
    for r in ingress {
        if port_of(r) != 8081 {
            assert!(r.get("from").is_some(), "a rule without `from` opens port {} to all", port_of(r));
        }
    }
    let egress: Vec<i64> = np["spec"]["egress"]
        .as_sequence()
        .unwrap()
        .iter()
        .flat_map(|r| r["ports"].as_sequence().unwrap().iter().map(|p| p["port"].as_i64().unwrap()))
        .collect();
    assert!(egress.iter().all(|p| *p == 53 || *p == 443), "egress only to DNS and the provider: {egress:?}");
    // The example that gives agent pods no egress except Guard and DNS.
    let ex = all.iter().find(|(f, _)| f.starts_with("examples/")).unwrap();
    let ports: Vec<i64> = ex.1["spec"]["egress"]
        .as_sequence()
        .unwrap()
        .iter()
        .flat_map(|r| r["ports"].as_sequence().unwrap().iter().map(|p| p["port"].as_i64().unwrap()))
        .collect();
    assert!(ports.iter().all(|p| *p == 53 || *p == 8080));
}

/// Load a deploy file's guard.toml as Guard would. The environment is not ours to set, so the reference to the
/// provider key is filled with a `${file:}` reference to a temporary file (the production profile refuses a literal).
fn load_guard_toml(toml_text: &str, key_ref: &str) -> (geo_guard::config::Config, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("provider_key");
    std::fs::write(&key, "sk-test\n").unwrap();
    let fill = format!("${{file:{}}}", key.display());
    assert!(toml_text.contains(key_ref), "the key is a reference");
    let mut t: toml::Table = toml_text.replace(key_ref, &fill).parse().unwrap();
    t.insert("state".into(), toml::Value::String(dir.path().join("state").display().to_string()));
    t.insert("bundle".into(), toml::Value::String(dir.path().join("bundle.json").display().to_string()));
    let p = dir.path().join("guard.toml");
    std::fs::write(&p, toml::to_string(&t).unwrap()).unwrap();
    (geo_guard::config::Config::load(&p).unwrap(), dir)
}

#[test]
fn the_configmap_holds_a_production_guard_toml_with_tls_that_loads_and_no_secret() {
    let all = k8s_all();
    let cm = kind(&all, "ConfigMap")[0];
    let toml_text = cm["data"]["guard.toml"].as_str().unwrap();
    let (cfg, _dir) = load_guard_toml(toml_text, "${env:PROVIDER_API_KEY}");
    assert!(cfg.production(), "the Kubernetes files run the production profile");
    assert!(cfg.literal_secrets.is_empty());
    assert_eq!(cfg.health_listen.as_deref(), Some("0.0.0.0:8081"));
    assert_eq!(cfg.listen, "0.0.0.0:8080");
    // The admin port is off loopback, so TLS is required; the files are the Secret's mount.
    let tls = cfg.listen_tls.as_ref().expect("listen_tls");
    assert_eq!(tls.cert_file, std::path::Path::new("/etc/geo-guard-tls/tls.crt"));
    assert_eq!(tls.key_file, std::path::Path::new("/etc/geo-guard-tls/tls.key"));
    // The Deployment's grace period covers the upstream timeout plus 15 s (the spec).
    let dep = kind(&all, "Deployment")[0];
    let grace = dep["spec"]["template"]["spec"]["terminationGracePeriodSeconds"].as_u64().unwrap();
    assert!(
        grace * 1000 >= cfg.upstream_timeout_ms + 15_000,
        "grace {grace}s vs timeout {} ms",
        cfg.upstream_timeout_ms
    );
}

#[test]
fn compose_has_the_restart_policy_health_check_volume_secret_and_a_tls_front_that_owns_the_network() {
    let c = &docs("compose/compose.yaml")[0];
    let g = &c["services"]["guard"];
    assert_eq!(g["restart"].as_str(), Some("unless-stopped"));
    assert_eq!(g["read_only"].as_bool(), Some(true));
    assert_eq!(g["healthcheck"]["test"][3].as_str(), Some("127.0.0.1:8081/readyz"));
    assert!(g["secrets"].as_sequence().unwrap().iter().any(|s| s.as_str() == Some("provider_key")));
    assert!(c["secrets"]["provider_key"]["file"].is_string());
    assert!(c["volumes"].as_mapping().unwrap().contains_key("guard-state"));
    // Guard publishes nothing and shares the TLS front's network namespace: the front's TLS ports are the only way in.
    assert!(g.get("ports").is_none(), "Guard must not publish a port of its own");
    assert_eq!(g["network_mode"].as_str(), Some("service:tls"));
    let tls = &c["services"]["tls"];
    assert!(tls.get("profiles").is_none(), "the TLS front is not optional in the production profile");
    let published: Vec<&str> = tls["ports"].as_sequence().unwrap().iter().filter_map(|p| p.as_str()).collect();
    assert_eq!(published, ["8443:8443", "8444:8444"]);
    let caddy = std::fs::read_to_string(root().join("compose/Caddyfile")).unwrap();
    assert!(caddy.contains("reverse_proxy 127.0.0.1:8080") && caddy.contains("reverse_proxy 127.0.0.1:8082"));
}

#[test]
fn the_compose_example_guard_toml_is_production_and_keeps_everything_on_loopback() {
    let text = std::fs::read_to_string(root().join("compose/guard.example.toml")).unwrap();
    let (cfg, _dir) = load_guard_toml(&text, "${file:/run/secrets/provider_key}");
    assert!(cfg.production());
    assert!(cfg.literal_secrets.is_empty());
    for a in [&cfg.listen, &cfg.admin_listen, cfg.health_listen.as_ref().unwrap()] {
        assert!(a.starts_with("127.0.0.1:"), "{a}: Guard listens on loopback behind the front");
    }
    // The front proxies to those ports.
    let caddy = std::fs::read_to_string(root().join("compose/Caddyfile")).unwrap();
    assert!(caddy.contains(&format!("reverse_proxy {}", cfg.listen)));
    assert!(caddy.contains(&format!("reverse_proxy {}", cfg.admin_listen)));
}

/// Slices 10-11: the Kubernetes variant for several replicas on PostgreSQL, with the one ledger writer.
#[test]
fn the_shared_variant_rolls_two_replicas_without_a_gap_and_runs_one_ledger_writer_on_its_own_volume() {
    let mut all = vec![];
    for f in [
        "namespace.yaml",
        "configmap.yaml",
        "deployment.yaml",
        "ledger-writer.yaml",
        "service.yaml",
        "pdb.yaml",
        "networkpolicy.yaml",
    ] {
        for d in docs(&format!("k8s-shared/{f}")) {
            all.push((f.to_string(), d));
        }
    }
    let k = &docs("k8s-shared/kustomization.yaml")[0];
    assert_eq!(k["resources"].as_sequence().unwrap().len(), 7);
    let deps = kind(&all, "Deployment");
    assert_eq!(deps.len(), 2);
    let guard = deps.iter().find(|d| d["metadata"]["name"].as_str() == Some("geo-guard")).unwrap();
    assert_eq!(guard["spec"]["replicas"].as_i64(), Some(2));
    assert_eq!(guard["spec"]["strategy"]["type"].as_str(), Some("RollingUpdate"));
    assert_eq!(guard["spec"]["strategy"]["rollingUpdate"]["maxUnavailable"].as_i64(), Some(0));
    let vols = guard["spec"]["template"]["spec"]["volumes"].as_sequence().unwrap();
    assert!(vols.iter().all(|v| v.get("persistentVolumeClaim").is_none()), "a replica keeps no volume of its own");
    let writer = deps.iter().find(|d| d["metadata"]["name"].as_str() == Some("geo-guard-ledger-writer")).unwrap();
    assert_eq!(writer["spec"]["replicas"].as_i64(), Some(1));
    assert_eq!(writer["spec"]["strategy"]["type"].as_str(), Some("Recreate"));
    let wc = &writer["spec"]["template"]["spec"]["containers"][0];
    assert_eq!(wc["args"][0].as_str(), Some("ledger-writer"));
    assert_eq!(wc["securityContext"]["readOnlyRootFilesystem"].as_bool(), Some(true));
    let pvc = kind(&all, "PersistentVolumeClaim")[0];
    assert_eq!(pvc["spec"]["accessModes"][0].as_str(), Some("ReadWriteOnce"));
    // The database URL is a Secret reference in both, and the config names it by reference.
    for d in &deps {
        let env = d["spec"]["template"]["spec"]["containers"][0]["env"].as_sequence().unwrap();
        let u = env.iter().find(|e| e["name"].as_str() == Some("DATABASE_URL")).unwrap();
        assert!(u.get("value").is_none() && u["valueFrom"]["secretKeyRef"]["key"].as_str() == Some("database_url"));
    }
    let cm = kind(&all, "ConfigMap")[0];
    let dir = tempfile::tempdir().unwrap();
    let url = dir.path().join("database_url");
    std::fs::write(&url, "postgres://guard:x@db.example/guard\n").unwrap();
    let text = cm["data"]["guard.toml"]
        .as_str()
        .unwrap()
        .replace("${env:DATABASE_URL}", &format!("${{file:{}}}", url.display()));
    let (cfg, _d) = load_guard_toml(&text, "${env:PROVIDER_API_KEY}");
    assert!(cfg.production() && cfg.database_url.is_some() && cfg.literal_secrets.is_empty());
    assert!(cfg.ledger_listen.as_deref().is_some_and(geo_guard::config::is_loopback), "the export stays on loopback");
    assert_eq!(cfg.evidence_dir.as_deref(), Some(std::path::Path::new("/var/lib/geo-guard-ledger")));
    // The writer's volume is the one the config names.
    let mounts = wc["volumeMounts"].as_sequence().unwrap();
    assert!(mounts.iter().any(|m| m["mountPath"].as_str() == Some("/var/lib/geo-guard-ledger")));
}

/// Slice 3: the systemd units, read as plain `Key=Value` lines (systemd-analyze is not available everywhere;
/// the R13-guard-systemd case runs them on a Linux VM).
fn unit(rel: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let text = std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    let mut m: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut section = String::new();
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(s) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.to_string();
        } else {
            let (k, v) = l.split_once('=').unwrap_or_else(|| panic!("{rel}: not Key=Value: {l}"));
            m.entry(format!("{section}.{k}")).or_default().push(v.to_string());
        }
    }
    m
}

#[test]
fn systemd_units_notify_watch_restart_and_lock_down() {
    for rel in ["systemd/geo-guard@.service", "systemd/user/geo-guard@.service"] {
        let u = unit(rel);
        let one = |k: &str| u.get(k).unwrap_or_else(|| panic!("{rel}: {k} missing"))[0].clone();
        assert_eq!(one("Service.Type"), "notify", "{rel}");
        assert_eq!(one("Service.WatchdogSec"), "30", "{rel}");
        assert_eq!(one("Service.Restart"), "on-failure", "{rel}");
        assert_eq!(one("Service.StateDirectory"), "geo-guard/%i", "{rel}");
        assert_eq!(one("Service.NoNewPrivileges"), "yes", "{rel}");
        assert_eq!(one("Service.ProtectSystem"), "strict", "{rel}");
        assert!(one("Service.ExecStart").contains(" run --config "), "{rel}");
        // It must outlast the drain and the calls in flight.
        assert!(one("Service.TimeoutStopSec").parse::<u32>().unwrap() >= 30, "{rel}");
    }
    let sys = unit("systemd/geo-guard@.service");
    assert!(sys["Service.LoadCredential"][0].starts_with("provider_key:"));
    assert_eq!(sys["Install.WantedBy"][0], "multi-user.target");
    assert_eq!(unit("systemd/user/geo-guard@.service")["Install.WantedBy"][0], "default.target");
}
