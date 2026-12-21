//! What the workload executor (geo-host) needs from an environment: a
//! driver on the application network that sends HTTP requests concurrently,
//! process execution with its exit status, model scripts for supplied
//! conversations, and the list of stores whose effects are not observed.

use crate::runtime::{Env, dk};
use crate::tools::DOUBLE_PORT;
use anyhow::{Context, Result, anyhow, bail};
use geo_contracts::ServiceKind;
use serde_json::{Value as J, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn docker() -> Command {
    Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()))
}

impl Env {
    /// The driver container on the network `service` is reachable on
    /// (started once; removed with the environment). It runs the gateway
    /// image's idle mode and sends requests with `fetch-batch`.
    pub fn driver(&mut self, service: &str) -> Result<String> {
        let net = self.network_for(service);
        let key = format!("driver:{net}");
        if let Some(c) = self.state.containers.get(&key) {
            return Ok(c.clone());
        }
        self.ensure_gateway_image()?;
        let name = format!("geo-{}-driver-{}", self.state.instance, self.state.containers.len());
        let mut a: Vec<String> =
            vec!["run".into(), "-d".into(), "--name".into(), name.clone(), "--network".into(), net];
        a.extend(self.label_args("env-driver"));
        a.push(self.state.gateway_image.clone().context("gateway image")?);
        a.push("idle".into());
        dk(&a.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.state.containers.insert(key, name.clone());
        Ok(name)
    }

    /// The trial network (application services are all on it).
    fn network_for(&self, _service: &str) -> String {
        self.state.network.clone()
    }

    /// Run a shell command in a service: (exit code, stdout, stderr).
    pub fn exec_status(&self, id: &str, script: &str) -> Result<(i64, String, String)> {
        exec_in(self.container(id).ok_or_else(|| anyhow!("no running service {id}"))?, script)
    }

    /// Load a supplied conversation's assistant turns into the model
    /// stand-in (answered only for this first user turn; cleared at reset).
    pub fn load_model_script(&self, model: &str, user: &str, turns: &J) -> Result<()> {
        let c = self
            .state
            .containers
            .get(&format!("model:{model}"))
            .cloned()
            .ok_or_else(|| anyhow!("model {model} has no scripted stand-in (replay mode has no upstream)"))?;
        self.fetch_in(
            &c,
            "PUT",
            &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/script"),
            Some(json!({"user": user, "turns": turns}).to_string().as_bytes()),
        )?;
        Ok(())
    }

    /// Give the model stand-ins identifiers read from the project's own data (record keys, by collection): the
    /// stand-in reuses them for identifier arguments before it invents any. Cleared at reset.
    pub fn seed_model_ids(&self, names: &[(String, Vec<String>)]) -> Result<usize> {
        let body =
            json!({"names": names.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<_, _>>()});
        let mut n = 0;
        for m in &self.spec.models {
            let Some(c) = self.state.containers.get(&format!("model:{}", m.id)).cloned() else { continue };
            self.fetch_in(
                &c,
                "PUT",
                &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/seed_ids"),
                Some(body.to_string().as_bytes()),
            )?;
            n += 1;
        }
        Ok(n)
    }

    /// Give the model stand-ins the sizes the declared rules care about, by argument name (`numbers`: `{name: [{value, up, why}]}`),
    /// and a seed fixed by the task: the stand-in picks one by the seed for number arguments.
    /// Cleared at reset.
    pub fn hint_model_numbers(&self, numbers: &J, seed: usize) -> Result<usize> {
        let body = json!({"numbers": numbers, "seed": seed});
        let mut n = 0;
        for m in &self.spec.models {
            let Some(c) = self.state.containers.get(&format!("model:{}", m.id)).cloned() else { continue };
            self.fetch_in(
                &c,
                "PUT",
                &format!("http://127.0.0.1:{DOUBLE_PORT}/__geo/number_hints"),
                Some(body.to_string().as_bytes()),
            )?;
            n += 1;
        }
        Ok(n)
    }

    /// Backing services whose effects no gateway observes (e.g. a cache or
    /// broker): "nothing observed" does not mean "nothing written" there.
    pub fn unobserved_stores(&self) -> Vec<String> {
        self.spec
            .services
            .iter()
            .filter(|s| s.kind != ServiceKind::Application && !self.state.gateways.contains_key(s.id.as_str()))
            .map(|s| s.id.to_string())
            .collect()
    }
}

/// How long an application service that is running but not yet listening is given (a Node or JVM server starts
/// listening seconds after its process starts, and a service with no health check has no other readiness evidence
/// than "still running after 3 s").
const LISTEN_WAIT: Duration = Duration::from_secs(30);

fn refused(r: &J) -> bool {
    r["error"].as_str().is_some_and(|e| e.contains("Connection refused") || e.contains("os error 111"))
}

/// `fetch-batch` in a driver container (callable from any thread). A request refused at the connection (nothing was
/// listening: no request reached the service, so nothing can happen twice) is sent again every 2 s for up to 30 s.
pub fn batch(driver: &str, requests: &[J]) -> Result<Vec<J>> {
    let mut results = batch_once(driver, requests)?;
    let deadline = Instant::now() + LISTEN_WAIT;
    loop {
        let pending: Vec<usize> = results.iter().enumerate().filter(|(_, r)| refused(r)).map(|(i, _)| i).collect();
        if pending.is_empty() || Instant::now() >= deadline {
            return Ok(results);
        }
        std::thread::sleep(Duration::from_secs(2));
        let again: Vec<J> = pending.iter().map(|&i| requests[i].clone()).collect();
        for (i, r) in pending.into_iter().zip(batch_once(driver, &again)?) {
            results[i] = r;
        }
    }
}

fn batch_once(driver: &str, requests: &[J]) -> Result<Vec<J>> {
    let mut c = docker()
        .args(["exec", "-i", driver, "/geo-gateway", "fetch-batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    c.stdin.take().unwrap().write_all(&serde_json::to_vec(requests)?)?;
    let out = c.wait_with_output()?;
    if !out.status.success() {
        bail!("driver: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let v: Vec<J> = serde_json::from_slice(&out.stdout).context("driver output")?;
    if v.len() != requests.len() {
        bail!("driver answered {} of {} requests", v.len(), requests.len());
    }
    Ok(v)
}

/// A shell command in a container: (exit code, stdout, stderr).
pub fn exec_in(container: &str, script: &str) -> Result<(i64, String, String)> {
    let out = docker().args(["exec", container, "sh", "-c", script]).stdin(Stdio::null()).output()?;
    Ok((
        out.status.code().map_or(-1, i64::from),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}
