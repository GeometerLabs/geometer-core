//! An adapter in another process, over stdio (architecture §4.5): framed
//! geo/2 envelopes, 4-byte big-endian length plus canonical JSON.
//!
//! Turn taking: every frame the host writes (an envelope, or an empty frame
//! that polls) is answered by zero or more envelopes and then one empty
//! frame, so the host knows when the adapter waits without a timeout. A
//! `reset` envelope carries the context of the trial it begins: the adapter
//! accepts it when its generation exceeds the last one and answers with
//! nothing (the reset takes no sequence number of the trial); a refusal is an
//! `ack` with a rejected status.
//!
//! This side forwards the explorer's envelopes verbatim and returns the
//! adapter's as decoded, without deduplication, renumbering or repair: what
//! conformance checks is the adapter process, not this wrapper. Frames that
//! do not decode are kept in `undecodable`.

use geo_contracts::framing::{DEFAULT_MAX_FRAME, read_frame, write_frame};
use geo_contracts::*;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

/// Maximum number of non-empty frames accepted in a single adapter turn batch.
/// Prevents a misbehaving or hostile adapter from looping indefinitely without sending
/// the empty end-of-batch delimiter.
pub const MAX_BATCH_FRAMES: usize = 4096;

/// Maximum cumulative payload bytes accepted in a single adapter turn batch (32 MiB).
/// Bounds host memory usage even if an adapter streams maximum-sized frames.
pub const MAX_BATCH_BYTES: usize = 32 * 1024 * 1024;

/// Host-side [`geo_search::Adapter`] client wrapping a child process speaking framed
/// `geo/2` envelopes over stdin and stdout.
///
/// The child process is terminated and reaped when `StdioAdapter` is dropped.
pub struct StdioAdapter {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    generation: u64,
    /// Adapter output that was not a valid envelope (a protocol failure).
    pub undecodable: Vec<String>,
}

impl StdioAdapter {
    /// Spawn `cmd` with piped stdin/stdout (and inherited stderr) and wrap it as a
    /// `geo/2` stdio adapter.
    pub fn spawn(cmd: &mut std::process::Command) -> std::io::Result<StdioAdapter> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        Ok(StdioAdapter { child, stdin, stdout, generation: 0, undecodable: vec![] })
    }

    /// Ensure the next [`geo_search::Adapter::begin`] call uses a reset generation
    /// strictly greater than `floor` (used when resuming a persisted search frontier
    /// against a freshly spawned adapter process).
    pub fn set_generation_floor(&mut self, floor: u64) {
        if self.generation < floor {
            self.generation = floor;
        }
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        write_frame(&mut self.stdin, frame, DEFAULT_MAX_FRAME).map_err(|e| format!("{e:?}"))
    }

    /// Read framed adapter output until the empty end-of-batch delimiter frame,
    /// enforcing [`MAX_BATCH_FRAMES`] and [`MAX_BATCH_BYTES`].
    fn batch(&mut self) -> Result<Vec<Vec<u8>>, String> {
        let mut out = vec![];
        let mut total_bytes = 0usize;
        loop {
            let f = read_frame(&mut self.stdout, DEFAULT_MAX_FRAME).map_err(|e| format!("adapter output: {e:?}"))?;
            if f.is_empty() {
                return Ok(out);
            }
            if out.len() >= MAX_BATCH_FRAMES {
                return Err(format!("adapter batch exceeded maximum frame count ({MAX_BATCH_FRAMES})"));
            }
            total_bytes = total_bytes.saturating_add(f.len());
            if total_bytes > MAX_BATCH_BYTES {
                return Err(format!("adapter batch exceeded maximum size ({MAX_BATCH_BYTES} bytes)"));
            }
            out.push(f);
        }
    }

    fn decode(&mut self, frames: Vec<Vec<u8>>) -> Vec<Envelope> {
        frames
            .into_iter()
            .filter_map(|f| match Envelope::decode(&f) {
                Ok(e) => Some(e),
                Err(e) => {
                    self.undecodable.push(format!("{e}: {}", String::from_utf8_lossy(&f)));
                    None
                }
            })
            .collect()
    }
}

impl Drop for StdioAdapter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl geo_search::Adapter for StdioAdapter {
    fn begin(&mut self, session: &Id, trial: &Id) -> Result<ExecutionContext, String> {
        self.generation += 1;
        let context =
            ExecutionContext::TestTrial { campaign: None, trial: trial.clone(), generation: Some(self.generation) };
        let reset = Envelope {
            protocol: PROTOCOL.into(),
            session: session.clone(),
            context: context.clone(),
            seq: 0,
            command: Id::new(format!("reset-{}", self.generation)).unwrap(),
            body: Command::Reset { generation: self.generation },
        };
        self.send(&reset.encode())?;
        let answer = self.batch()?;
        if !answer.is_empty() {
            let detail = self
                .decode(answer)
                .into_iter()
                .next()
                .map(|e| format!("{:?}", e.body))
                .unwrap_or_else(|| "undecodable response".into());
            return Err(format!("reset not accepted: {detail}"));
        }
        Ok(context)
    }

    fn exchange(&mut self, inbox: &[Envelope]) -> Vec<Envelope> {
        let mut frames = vec![];
        let sent: Vec<Vec<u8>> =
            if inbox.is_empty() { vec![vec![]] } else { inbox.iter().map(|e| e.encode()).collect() };
        for f in sent {
            match self.send(&f).and_then(|_| self.batch()) {
                Ok(b) => frames.extend(b),
                Err(e) => {
                    self.undecodable.push(e);
                    break;
                }
            }
        }
        self.decode(frames)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use geo_search::Adapter as _;

    #[test]
    fn begin_fails_closed_on_garbage_reset_response() {
        let mut cmd = std::process::Command::new("sh");
        // Emit a 5-byte garbage frame ("hello") followed by the empty end-of-batch delimiter.
        cmd.args(["-c", "printf '\\000\\000\\000\\005hello\\000\\000\\000\\000'"]);
        let mut adapter = StdioAdapter::spawn(&mut cmd).unwrap();
        let err = adapter.begin(&Id::new("s1").unwrap(), &Id::new("t1").unwrap()).unwrap_err();
        assert!(err.contains("reset not accepted"), "unexpected error: {err}");
        assert!(!adapter.undecodable.is_empty());
    }
}
