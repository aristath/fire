//! Pipelines as fire's code.
//!
//! A pipeline is not a definition interpreted by an engine — it *is* code.
//! Some of fire's pipelines are Rust jobs; others are scripts under
//! `pipelines/` that fire spawns (Python, stdlib-only: they loop, check, and
//! launch agent sessions through `pi`). This module is the trigger side: the
//! scheduler runs a pipeline script on an interval, exactly as it runs any
//! other job. What the script does inside — which loops, which checks, which
//! prompts it launches, with which arguments — is the pipeline's own business,
//! decided when the pipeline is written, not here.
//!
//! On-demand runs do not come through this module: `fire-mcp call-pipeline`
//! (MCP tool or CLI) spawns the same script directly. One script, two doors —
//! the interval and the call — and no third meaning to "definition".

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::scheduler::Job;

/// Build the scheduler trigger for a pipeline script: every `interval`, run
/// `script` with the given environment. The script's own stdout/stderr flow
/// into fire's log; a failing exit is reported as a failed run, and the next
/// interval simply tries again.
pub fn script_job(
    name: &'static str,
    interval: Duration,
    python: String,
    script: PathBuf,
    env: Vec<(String, String)>,
) -> Job {
    Job {
        name,
        interval,
        requires: vec![],
        // A sweep launches one agent session per stale security; a full
        // universe sweep can run for hours. The script logs as it goes, so a
        // cancelled sweep still leaves a trail.
        timeout: Some(Duration::from_secs(6 * 3600)),
        body: Arc::new(move || {
            let python = python.clone();
            let script = script.clone();
            let env = env.clone();
            Box::pin(async move {
                let mut cmd = tokio::process::Command::new(&python);
                cmd.arg(&script);
                for (key, value) in &env {
                    cmd.env(key, value);
                }
                let status = cmd
                    .status()
                    .await
                    .map_err(|e| format!("spawn {python} {script:?}: {e}"))?;
                if !status.success() {
                    return Err(format!("{name}: {script:?} exited with {status}").into());
                }
                Ok(())
            })
        }),
    }
}
