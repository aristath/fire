use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::scheduler::Job;

pub mod runner;
pub mod storage;
pub mod types;

pub use runner::{get_running_state, run_pipeline, RunnerConfig};
pub use storage::{
    ensure_schema, load_all_defs, load_all_statuses, load_def, load_due_defs, load_enabled_defs,
    mark_run, reset_run, save_def, seed_defaults,
};
pub use types::{is_valid_column, PipelineDef, PipelineRunResult, PipelineStatus, RunningInfo};

const TICK: Duration = Duration::from_secs(60);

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

pub fn pipeline_manager_job(db_path: String, config: RunnerConfig) -> Job {
    Job {
        name: "pipeline_manager",
        interval: TICK,
        requires: vec![],
        timeout: Some(Duration::from_secs(6 * 3600)),
        body: Arc::new(move || {
            let db_path = db_path.clone();
            let config = config.clone();
            Box::pin(async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let due = {
                    let conn = rusqlite::Connection::open(&db_path)?;
                    ensure_schema(&conn)?;
                    load_due_defs(&conn, now)?
                };
                for def in &due {
                    eprintln!("pipeline_manager: running '{}'", def.id);
                    match run_pipeline(&db_path, def, &config).await {
                        Ok(result) => {
                            eprintln!(
                                "pipeline_manager: '{}' done — {} stale, {} launched, {} failed",
                                def.id,
                                result.stale_securities,
                                result.sessions_launched,
                                result.sessions_failed
                            );
                        }
                        Err(e) => {
                            eprintln!("pipeline_manager: '{}' failed: {e}", def.id);
                        }
                    }
                    let conn = rusqlite::Connection::open(&db_path)?;
                    mark_run(&conn, &def.id, now)?;
                }
                Ok(())
            })
        }),
    }
}
