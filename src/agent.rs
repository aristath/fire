//! The agent backend seam — how fire runs an agent session.
//!
//! fire's AI pipeline talks to an agent (today: the `pi` CLI) through this
//! trait. One session is one prompt and one working directory: the agent
//! works inside that directory, writes its artifacts to disk, and exits. The
//! *files on disk* are the contract; the session's transcript is captured for
//! the logs. Nothing about the agent's tooling, model, or output style is
//! part of this seam, so swapping agents is one new implementation.

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Why an agent session failed, in fire's words.
#[derive(Debug)]
pub enum AgentError {
    /// The agent binary could not be spawned (missing, not executable, ...).
    SpawnFailed(String),
    /// The session did not finish within its time bound and was killed.
    TimedOut,
    /// The agent exited with a non-zero status.
    ExitedNonZero(i32),
    /// Waiting on or reading from the session failed.
    Io(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentError::SpawnFailed(m) => write!(f, "agent spawn failed: {m}"),
            AgentError::TimedOut => write!(f, "agent session timed out"),
            AgentError::ExitedNonZero(code) => write!(f, "agent exited with status {code}"),
            AgentError::Io(m) => write!(f, "agent session i/o error: {m}"),
        }
    }
}

impl std::error::Error for AgentError {}

/// One agent session: a prompt, a working directory, artifacts on disk.
///
/// [`run_session`](AgentBackend::run_session) is *blocking* (it waits out the
/// whole session); callers in async contexts run it on a blocking thread.
pub trait AgentBackend {
    /// Run one agent session with `prompt` inside `workdir`, which must
    /// exist. Returns the session's combined output transcript. Fails when
    /// the agent cannot start, times out (and is killed), or exits non-zero.
    fn run_session(
        &self,
        prompt: &str,
        workdir: &Path,
        timeout: Duration,
    ) -> Result<String, AgentError>;
}

/// The `pi` CLI in one-shot print mode.
///
/// `pi --print <prompt>` with the working directory set to the session's
/// artifact directory; stdout and stderr are captured as the transcript.
#[derive(Debug, Clone)]
pub struct PiBackend {
    binary: String,
}

impl PiBackend {
    /// `binary` is the agent executable on `PATH` (or an absolute path).
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
        }
    }
}

impl AgentBackend for PiBackend {
    fn run_session(
        &self,
        prompt: &str,
        workdir: &Path,
        timeout: Duration,
    ) -> Result<String, AgentError> {
        let mut child = Command::new(&self.binary)
            .arg("--print")
            .arg(prompt)
            .current_dir(workdir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| AgentError::SpawnFailed(e.to_string()))?;

        // Poll with a deadline; std::process has no wait-with-timeout.
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(None) => {
                    if started.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(AgentError::TimedOut);
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(Some(status)) => {
                    let mut transcript = String::new();
                    if let Some(mut out) = child.stdout.take() {
                        out.read_to_string(&mut transcript)
                            .map_err(|e| AgentError::Io(e.to_string()))?;
                    }
                    if let Some(mut err) = child.stderr.take() {
                        let mut stderr = String::new();
                        err.read_to_string(&mut stderr)
                            .map_err(|e| AgentError::Io(e.to_string()))?;
                        if !stderr.is_empty() {
                            transcript.push_str("\n[stderr]\n");
                            transcript.push_str(&stderr);
                        }
                    }
                    return if status.success() {
                        Ok(transcript)
                    } else {
                        Err(AgentError::ExitedNonZero(status.code().unwrap_or(-1)))
                    };
                }
                Err(e) => return Err(AgentError::Io(e.to_string())),
            }
        }
    }
}
