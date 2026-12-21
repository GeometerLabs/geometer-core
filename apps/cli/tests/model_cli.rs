//! `geo model` (R18, ADR-0031): the setting from the command line, the environment override for CI,
//! the existing `--model` flags winning, and getting the local model through a FAKE Ollama
//! (in-process). The real Ollama is never contacted and nothing is ever downloaded.

use serde_json::{Value as J, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

fn geo(home: &Path, fake: Option<&Fake>) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_geo"));
    c.arg("--home").arg(home);
    // Nothing of this machine's own settings leaks in.
    for v in [
        "GEO_MODEL",
        "GEO_MODEL_PROPOSALS",
        "GEO_MODEL_CHECK",
        "GEO_MODEL_API_KEY",
        "GEO_MODEL_CONSENT",
        "GEO_MODEL_PRICING",
        "GEO_MODEL_KEY_STORE",
        "GEO_MODEL_GATEWAY_URL",
        "OLLAMA_MODELS",
    ] {
        c.env_remove(v);
    }
    // A dead endpoint unless a fake is given: the real Ollama on 11434 is never touched.
    let ep = fake.map(|f| f.endpoint()).unwrap_or_else(|| {
        let p = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        format!("http://127.0.0.1:{p}")
    });
    c.env("GEO_OLLAMA_ENDPOINT", ep);
    c.env("HOME", home); // no ~/.ollama of this machine
    c.env("GEO_OLLAMA_BINARIES", ""); // no installed Ollama of this machine is started
    c.env("GEO_MODEL_KEY_STORE", "file"); // never the real Keychain
    c.env("PATH", "/usr/bin:/bin"); // no installed ollama found on PATH
    c
}

struct Fake {
    port: u16,
    log: Arc<Mutex<Vec<(String, String)>>>,
    models: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn start(answer: String) -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(vec![]));
        let models = Arc::new(Mutex::new(vec![]));
        let (l2, m2) = (log.clone(), models.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (l3, m3, a) = (l2.clone(), m2.clone(), answer.clone());
                std::thread::spawn(move || serve(c, l3, m3, a));
            }
        });
        Fake { port, log, models }
    }
    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn count(&self, path: &str) -> usize {
        self.log.lock().unwrap().iter().filter(|(_, p)| p == path).count()
    }
}

fn serve(mut c: TcpStream, log: Arc<Mutex<Vec<(String, String)>>>, models: Arc<Mutex<Vec<String>>>, answer: String) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    let mut line = String::new();
    if r.read_line(&mut line).is_err() {
        return;
    }
    let mut it = line.split_whitespace();
    let (m, p) = (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string());
    let mut len = 0usize;
    loop {
        let mut l = String::new();
        if r.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
            break;
        }
        if let Some(v) = l.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok();
    let body = String::from_utf8_lossy(&body).to_string();
    log.lock().unwrap().push((m.clone(), p.clone()));
    let ok = |c: &mut TcpStream, v: J| {
        let _ = write!(c, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{v}");
    };
    match (m.as_str(), p.as_str()) {
        ("GET", "/api/version") => ok(&mut c, json!({"version": "fake"})),
        ("GET", "/api/tags") => {
            let ms: Vec<J> = models.lock().unwrap().iter().map(|n| json!({"name": n})).collect();
            ok(&mut c, json!({"models": ms}))
        }
        ("POST", "/api/show") => ok(&mut c, json!({"details": {"format": "gguf"}})),
        ("POST", "/api/chat") => {
            assert!(body.contains("\"keep_alive\":0"), "{body}");
            ok(&mut c, json!({"message": {"content": answer}, "done": true, "prompt_eval_count": 10, "eval_count": 5}))
        }
        ("POST", "/api/pull") => {
            let _ = write!(c, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            for l in [
                json!({"status": "pulling manifest"}),
                json!({"status": "pulling a", "digest": "sha256:a", "total": 2_000_000_000u64, "completed": 1_000_000_000u64}),
                json!({"status": "pulling a", "digest": "sha256:a", "total": 2_000_000_000u64, "completed": 2_000_000_000u64}),
                json!({"status": "success"}),
            ] {
                let _ = writeln!(c, "{l}");
            }
            models.lock().unwrap().push("qwen3:8b".into());
        }
        _ => {
            let _ = write!(c, "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
        }
    }
}

fn status(home: &Path, fake: Option<&Fake>, env: &[(&str, &str)]) -> J {
    let mut c = geo(home, fake);
    c.args(["model", "--json"]);
    for (k, v) in env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn the_default_is_no_model_and_asks_nothing_of_anyone() {
    let home = tempfile::tempdir().unwrap();
    let v = status(home.path(), None, &[]);
    assert_eq!(v["scopes"]["proposals"]["choice"]["kind"], "none");
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "none");
    assert_eq!(v["geometer"]["available"], false);
    assert_eq!(v["local"]["ollama"], "missing");
    assert!(!home.path().join("model-setting.json").exists(), "reading the status writes nothing");
    let out = geo(home.path(), None).arg("model").output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("No model (deterministic rule sources only)") && t.contains("not available yet"), "{t}");
}

#[test]
fn use_sets_a_scope_and_the_environment_overrides_it() {
    let home = tempfile::tempdir().unwrap();
    let out = geo(home.path(), None).args(["model", "use", "local", "--scope", "check"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let v = status(home.path(), None, &[]);
    assert_eq!(v["scopes"]["check"]["choice"], json!({"kind": "local", "model": "qwen3:8b"}));
    assert_eq!(v["scopes"]["check"]["ready"], false, "the model is not downloaded");
    assert_eq!(v["scopes"]["proposals"]["choice"]["kind"], "none");
    let v = status(home.path(), None, &[("GEO_MODEL", "none")]);
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "none");
    assert_eq!(v["scopes"]["check"]["source"]["name"], "GEO_MODEL");
    // The file is unchanged by the environment.
    let v = status(home.path(), None, &[]);
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "local");
}

#[test]
fn hosted_choices_are_refused_without_the_agreement_and_while_unavailable() {
    let home = tempfile::tempdir().unwrap();
    let out = geo(home.path(), None)
        .args(["model", "use", "api", "--model", "m", "--base-url", "https://api.example.com/v1"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let e = String::from_utf8_lossy(&out.stderr);
    assert!(
        e.contains("leave this computer") && e.contains("nothing was changed") && e.contains("--yes-send-code"),
        "{e}"
    );
    assert!(!home.path().join("model-setting.json").exists());
    assert!(!home.path().join("model-consent.json").exists());
    let out = geo(home.path(), None).args(["model", "use", "geometer"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not available yet"));
    assert!(!home.path().join("model-setting.json").exists());
}

#[test]
fn your_own_api_needs_a_key_then_records_the_choice_and_the_agreement_but_never_the_key() {
    let home = tempfile::tempdir().unwrap();
    let use_api = |key: Option<&str>| {
        let mut c = geo(home.path(), None);
        c.args([
            "model",
            "use",
            "api",
            "--scope",
            "proposals",
            "--model",
            "m",
            "--base-url",
            "https://api.example.com/v1",
            "--yes-send-code",
        ]);
        if let Some(k) = key {
            c.env("MY_KEY", k).args(["--key-env", "MY_KEY"]);
        }
        c.output().unwrap()
    };
    // No key: refused in words; nothing is recorded (not even the agreement).
    let out = use_api(None);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs its key"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!home.path().join("model-setting.json").exists());
    let out = use_api(Some("sk-very-secret-1234"));
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let v = status(home.path(), None, &[]);
    let p = &v["scopes"]["proposals"];
    assert_eq!(p["choice"], json!({"kind": "api", "base_url": "https://api.example.com/v1", "model": "m"}));
    assert_eq!(
        (p["consent"].as_bool(), p["key_stored"].as_bool(), p["ready"].as_bool()),
        (Some(true), Some(true), Some(true))
    );
    assert_eq!(p["limit"], json!({"usd_micros": 1_000_000, "tokens": 20_000}));
    assert_eq!(v["scopes"]["check"]["choice"]["kind"], "none", "the other use is unchanged and has no agreement");
    // The key is in its own private file (the test store), never in the setting or the agreement.
    let key_file = home.path().join("model-keys/api.example.com");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777, 0o600);
    for f in ["model-setting.json", "model-consent.json"] {
        assert!(!std::fs::read_to_string(home.path().join(f)).unwrap().contains("sk-very-secret"), "{f}");
    }
    assert!(!String::from_utf8_lossy(&out.stdout).contains("sk-very-secret"));
    // CI: the environment chooses a hosted model; without the agreement it is not used.
    let v = status(home.path(), None, &[("GEO_MODEL_CHECK", "api:m@https://api.example.com/v1")]);
    assert_eq!(v["scopes"]["check"]["ready"], false);
    assert!(v["scopes"]["check"]["note"].as_str().unwrap().contains("GEO_MODEL_CONSENT=check"));
    let v = status(
        home.path(),
        None,
        &[("GEO_MODEL_CHECK", "api:m@https://api.example.com/v1"), ("GEO_MODEL_CONSENT", "check")],
    );
    assert_eq!(v["scopes"]["check"]["ready"], true);
}

fn project(d: &Path) -> PathBuf {
    let w = |rel: &str, text: &str| {
        let p = d.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    w(
        "app/compose.yaml",
        "services:\n  db:\n    image: postgres:16-alpine\n    volumes:\n      - ./db:/docker-entrypoint-initdb.d\n",
    );
    w("app/db/01.sql", "CREATE TABLE redemptions (id SERIAL PRIMARY KEY, code TEXT NOT NULL);\n");
    w(
        "app/test/redeem.test.ts",
        "it('redeems once', async () => {\n  await expect(redeem('A')).rejects.toThrow('already redeemed');\n});\n",
    );
    let s = json!({"responses": [{"text": json!({"proposals": []}).to_string()}]});
    w("script.json", &s.to_string());
    d.join("app")
}

#[test]
fn rules_propose_uses_the_setting_only_when_one_is_chosen_and_the_model_flag_wins() {
    let (d, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = project(d.path());
    let answer = json!({"proposals": [{"family": "unique_key", "table": "db.redemptions", "columns": ["code"],
        "citations": [{"path": "test/redeem.test.ts", "start_line": 2, "end_line": 2}]}]});
    let fake = Fake::start(answer.to_string());
    fake.models.lock().unwrap().push("qwen3:8b".into());
    let propose = |env: &[(&str, &str)], extra: &[&str]| -> (J, String) {
        let mut c = geo(home.path(), Some(&fake));
        c.args(["rules", "propose", "--json"]).args(extra).arg(&root);
        for (k, v) in env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        (serde_json::from_slice(&out.stdout).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    // The default: no model, no call of any kind (even with a server listening).
    let (r, _) = propose(&[], &[]);
    assert!(r["model"].is_null());
    assert_eq!(fake.count("/api/chat"), 0);
    // A stored choice for `check` only does not reach suggestions.
    geo(home.path(), Some(&fake)).args(["model", "use", "local", "--scope", "check"]).output().unwrap();
    propose(&[], &[]);
    assert_eq!(fake.count("/api/chat"), 0);
    // --model scripted wins over an environment choice.
    let script = d.path().join("script.json");
    let (r, _) =
        propose(&[("GEO_MODEL", "local")], &["--model", "scripted", "--model-script", script.to_str().unwrap()]);
    assert_eq!(r["model"]["backend"], "scripted");
    assert_eq!(fake.count("/api/chat"), 0, "the flag won: the fake was not asked");
    // The setting for suggestions (here by environment, as in CI): one call, recorded.
    geo(home.path(), Some(&fake))
        .args(["rules", "propose", "--json", "--model", "scripted", "--model-script", script.to_str().unwrap()])
        .arg(&root)
        .output()
        .unwrap();
    let home2 = tempfile::tempdir().unwrap();
    let mut c = geo(home2.path(), Some(&fake));
    c.env("GEO_MODEL_PROPOSALS", "local").args(["rules", "propose", "--json"]).arg(&root);
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let r: J = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["model"]["backend"], "ollama");
    assert_eq!((r["model"]["outcome"].as_str(), r["model"]["proposals_read"].as_u64()), (Some("completed"), Some(1)));
    assert_eq!(r["model"]["model"], "qwen3:8b");
    assert_eq!(fake.count("/api/chat"), 1);
    // Running it again replays the stored answer: no second call.
    let mut c = geo(home2.path(), Some(&fake));
    c.env("GEO_MODEL_PROPOSALS", "local").args(["rules", "propose", "--json"]).arg(&root);
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fake.count("/api/chat"), 1, "replayed, not asked again");
    // A setting that cannot be used falls back to the deterministic candidates, in words.
    let home3 = tempfile::tempdir().unwrap();
    let mut c = geo(home3.path(), None);
    c.env("GEO_MODEL_PROPOSALS", "local").args(["rules", "propose", "--json"]).arg(&root);
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("was not used"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn setup_local_finds_the_running_ollama_and_downloads_with_progress() {
    let home = tempfile::tempdir().unwrap();
    let fake = Fake::start("{}".into());
    let out = geo(home.path(), Some(&fake)).args(["model", "setup-local"]).output().unwrap();
    let e = String::from_utf8_lossy(&out.stderr);
    // The fake's disk and memory are the real machine's; skip the assertion on resources if short.
    if out.status.code() == Some(3) {
        assert!(e.contains("memory") || e.contains("disk"), "{e}");
        assert_eq!(fake.count("/api/pull"), 0);
        return;
    }
    assert_eq!(out.status.code(), Some(0), "{e}");
    assert!(e.contains("Downloading qwen3:8b: 2.0 GB of 2.0 GB (100%)"), "{e}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("qwen3:8b is ready"));
    assert_eq!(fake.count("/api/pull"), 1);
    assert!(!home.path().join("ollama").exists(), "the running Ollama was used; nothing downloaded");
}

#[test]
fn forget_takes_back_the_agreement_and_the_key_and_price_records_a_price() {
    let home = tempfile::tempdir().unwrap();
    let out = geo(home.path(), None)
        .env("MY_KEY", "sk-forget-me-1234")
        .args([
            "model",
            "use",
            "api",
            "--model",
            "m",
            "--base-url",
            "https://api.example.com/v1",
            "--key-env",
            "MY_KEY",
            "--yes-send-code",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let v = status(home.path(), None, &[]);
    assert_eq!(v["scopes"]["check"]["consent"], true);
    // Withdraw the agreement for one use only.
    let out = geo(home.path(), None).args(["model", "forget", "api.example.com", "--scope", "check"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v = status(home.path(), None, &[]);
    assert_eq!(
        (v["scopes"]["check"]["consent"].as_bool(), v["scopes"]["proposals"]["consent"].as_bool()),
        (Some(false), Some(true))
    );
    // Then the other, and the key.
    geo(home.path(), None).args(["model", "forget", "api.example.com", "--key"]).output().unwrap();
    let v = status(home.path(), None, &[]);
    assert_eq!(
        (v["scopes"]["proposals"]["consent"].as_bool(), v["scopes"]["proposals"]["key_stored"].as_bool()),
        (Some(false), Some(false))
    );
    assert!(!home.path().join("model-keys/api.example.com").exists());
    let out = geo(home.path(), None).args(["model", "forget", "api.example.com"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("nothing to remove"));
    // A price is recorded in the provider's price file, in millionths of a dollar.
    let out = geo(home.path(), None)
        .args([
            "model",
            "price",
            "api.example.com",
            "m",
            "--input-usd-per-mtok",
            "0.15",
            "--output-usd-per-mtok",
            "0.6",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let p: J = serde_json::from_slice(&std::fs::read(home.path().join("model-pricing.json")).unwrap()).unwrap();
    assert_eq!(
        p["api.example.com/m"],
        json!({"input_usd_micros_per_mtok": 150_000, "output_usd_micros_per_mtok": 600_000})
    );
}
