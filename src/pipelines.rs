use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::scheduler::Job;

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
