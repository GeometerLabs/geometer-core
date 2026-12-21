//! Host side of protocol gateways: the gateway image (built from the
//! embedded static binary, no pull), and a collector per gateway that reads
//! framed Envelopes over `docker exec -i <gw> /geo-gateway relay` and
//! validates them with the R1 SessionGuard (stale, duplicate and
//! out-of-order envelopes are rejected and counted, never applied).
//! A controlled gateway's offers, acknowledgments and settlements are kept
//! for the live adapter (`Collector::control`); permits go back as `apply`.

use anyhow::{Context, Result, bail};
use geo_contracts::framing::{DEFAULT_MAX_FRAME, read_frame, write_frame};
use geo_contracts::session::{Effect, SessionGuard};
use geo_contracts::*;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const CONTROL_SOCKET: &str = "/control.sock";

/// Content digest of the embedded gateway binary (protocol gateways, tool
/// doubles and the model stand-in): a replay pins it as an adapter build
/// (geo-host replay, plan R9).
pub fn binary_digest() -> Digest {
    Digest::of(geo_gateway_embed::BINARY)
}

/// Build the gateway image (FROM scratch + the embedded binary).
pub fn build_image(tag: &str, labels: &[String]) -> Result<()> {
    let dir =
        std::env::temp_dir().join(format!("geo-gw-image-{}-{}", std::process::id(), tag.replace([':', '/'], "_")));
    std::fs::create_dir_all(&dir)?;
    let bin = dir.join("geo-gateway");
    std::fs::write(&bin, geo_gateway_embed::BINARY)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::write(
        dir.join("Dockerfile"),
        "FROM scratch\nCOPY geo-gateway /geo-gateway\nENTRYPOINT [\"/geo-gateway\"]\n",
    )?;
    let mut args = vec!["build".to_string(), "-q".into(), "-t".into(), tag.into()];
    args.extend(labels.iter().cloned());
    args.push(dir.to_string_lossy().into());
    let out = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into())).args(&args).output()?;
    let _ = std::fs::remove_dir_all(&dir);
    if !out.status.success() {
        bail!("building the gateway image: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[derive(Debug, Default, Clone)]
pub struct Health {
    /// The gateway's adapter manifest (Hello).
    pub manifest: Option<AdapterManifest>,
    /// Observations the gateway reported dropping (bounded buffer overflow).
    pub dropped: u64,
    /// Envelopes the session guard rejected, by status.
    pub rejected: Vec<String>,
    /// The relay ended (gateway gone or channel broken).
    pub disconnected: bool,
}

/// Controlled-mode messages from a gateway (offer, ack, settle), in
/// arrival order, with a condition variable to wait on.
pub type ControlQueue = Arc<(Mutex<Vec<Effect>>, Condvar)>;

/// A doorbell shared by every collector of an environment: rung each time a
/// controlled gateway's offer, acknowledgment or settlement arrives, so a host
/// waiting on several gateways wakes at the event instead of polling.
pub type Bell = Arc<(Mutex<u64>, Condvar)>;

pub fn new_bell() -> Bell {
    Arc::new((Mutex::new(0), Condvar::new()))
}

/// The bell's count now (take it before draining, then wait for it to move).
pub fn bell_count(b: &Bell) -> u64 {
    *b.0.lock().unwrap()
}

/// Wait until the bell has rung since `seen` or `timeout` passed; true if it rang.
pub fn bell_wait(b: &Bell, seen: u64, timeout: Duration) -> bool {
    let g = b.0.lock().unwrap();
    if *g != seen {
        return true;
    }
    let (g, _) = b.1.wait_timeout(g, timeout).unwrap();
    *g != seen
}

pub struct Collector {
    pub service: String,
    child: Child,
    stdin: ChildStdin,
    session: Id,
    host_seq: u64,
    obs: Arc<Mutex<Vec<Observation>>>,
    health: Arc<Mutex<Health>>,
    guard: Arc<Mutex<SessionGuard>>,
    control: ControlQueue,
}

fn trial_id(generation: u64) -> Id {
    Id::new(format!("gen-{generation}")).unwrap()
}

impl Collector {
    pub fn start(service: &str, container: &str, session: &str, generation: u64, bell: Bell) -> Result<Collector> {
        let mut child = Command::new(std::env::var("GEO_DOCKER").unwrap_or_else(|_| "docker".into()))
            .args(["exec", "-i", container, "/geo-gateway", "relay", CONTROL_SOCKET])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting the gateway relay")?;
        let stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let session_id = Id::new(session.to_string())?;
        let guard = Arc::new(Mutex::new(SessionGuard::new(session_id.clone(), trial_id(generation), generation)));
        let obs = Arc::new(Mutex::new(vec![]));
        let health = Arc::new(Mutex::new(Health::default()));
        let control: ControlQueue = Arc::new((Mutex::new(vec![]), Condvar::new()));
        let (g, o, h, c) = (guard.clone(), obs.clone(), health.clone(), control.clone());
        let bell2 = bell.clone();
        std::thread::spawn(move || {
            loop {
                let frame = match read_frame(&mut stdout, DEFAULT_MAX_FRAME) {
                    Ok(f) => f,
                    Err(_) => {
                        h.lock().unwrap().disconnected = true;
                        return;
                    }
                };
                let r = g.lock().unwrap().receive(&frame);
                match r.effect {
                    Some(Effect::Hello(m)) => h.lock().unwrap().manifest = Some(m),
                    Some(Effect::Observe(ob)) => {
                        // Loss is counted in health and kept as evidence: rules
                        // must see it to refuse absence-based verdicts.
                        if ob.op.boundary == Boundary::Custom
                            && ob.op.name == "gateway.loss"
                            && let Some(n) = ob.values.get("dropped_total").and_then(Value::as_i128)
                        {
                            h.lock().unwrap().dropped = n as u64;
                        }
                        o.lock().unwrap().push(ob);
                    }
                    Some(e @ (Effect::Offer(_) | Effect::Ack { .. } | Effect::Settle { .. })) => {
                        c.0.lock().unwrap().push(e);
                        c.1.notify_all();
                        *bell2.0.lock().unwrap() += 1;
                        bell2.1.notify_all();
                    }
                    Some(_) => {}
                    None => h.lock().unwrap().rejected.push(format!("{}: {}", r.status.as_str(), r.detail)),
                }
            }
        });
        Ok(Collector {
            service: service.into(),
            child,
            stdin,
            session: session_id,
            host_seq: 0,
            obs,
            health,
            guard,
            control,
        })
    }

    /// Move to a new trial generation: the gateway tags later observations
    /// with it and the guard rejects stragglers from the old one.
    pub fn reset(&mut self, generation: u64) -> Result<()> {
        let context = self.guard.lock().unwrap().context().clone();
        let e = Envelope {
            protocol: PROTOCOL.into(),
            session: self.session.clone(),
            context,
            seq: self.host_seq,
            command: Id::new(format!("host-{}", self.host_seq))?,
            body: geo_contracts::Command::Reset { generation },
        };
        self.host_seq += 1;
        write_frame(&mut self.stdin, &e.encode(), DEFAULT_MAX_FRAME).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        self.stdin.flush()?;
        self.guard.lock().unwrap().begin_trial(trial_id(generation), generation);
        // Control messages of the fenced trial are obsolete.
        self.control.0.lock().unwrap().clear();
        Ok(())
    }

    /// Apply a decision in the gateway (e.g. arm a one-shot fault).
    pub fn apply(&mut self, decision: &str) -> Result<()> {
        self.apply_choice(decision, "once")
    }

    pub fn apply_choice(&mut self, decision: &str, choice: &str) -> Result<()> {
        self.permit(decision, choice).map(|_| ())
    }

    /// Send `apply` in the current trial; returns its command id (a
    /// controlled gateway acknowledges it by that id).
    pub fn permit(&mut self, decision: &str, choice: &str) -> Result<Id> {
        let context = self.guard.lock().unwrap().context().clone();
        let command = Id::new(format!("host-{}", self.host_seq))?;
        let e = Envelope {
            protocol: PROTOCOL.into(),
            session: self.session.clone(),
            context,
            seq: self.host_seq,
            command: command.clone(),
            body: geo_contracts::Command::Apply { decision: Id::new(decision)?, choice: Id::new(choice)? },
        };
        self.host_seq += 1;
        write_frame(&mut self.stdin, &e.encode(), DEFAULT_MAX_FRAME).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        self.stdin.flush()?;
        Ok(command)
    }

    /// Ask the gateway to acknowledge once every observation it queued so far
    /// has been written to the control stream (`geo-flush`); returns the
    /// command id to wait for with [`Collector::wait_ack`].
    pub fn flush_request(&mut self) -> Result<Id> {
        self.permit("geo-flush", "barrier")
    }

    /// Wait up to `timeout` for the acknowledgment of `of`, leaving every other
    /// control message queued. True when it arrived.
    pub fn wait_ack(&self, of: &Id, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let (m, cv) = &*self.control;
        let mut q = m.lock().unwrap();
        loop {
            if let Some(i) = q.iter().position(|e| matches!(e, Effect::Ack { of: o, .. } if o == of)) {
                q.remove(i);
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            q = cv.wait_timeout(q, deadline - now).unwrap().0;
        }
    }

    /// Controlled-mode messages received so far (drained).
    pub fn take_control(&self) -> Vec<Effect> {
        std::mem::take(&mut *self.control.0.lock().unwrap())
    }

    /// The queue itself, for waiting on several gateways at once.
    pub fn control(&self) -> ControlQueue {
        self.control.clone()
    }

    pub fn take(&self) -> Vec<Observation> {
        std::mem::take(&mut *self.obs.lock().unwrap())
    }

    pub fn health(&self) -> Health {
        self.health.lock().unwrap().clone()
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
