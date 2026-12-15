//! fire — the runtime.
//!
//! A single long-running process. The `scheduler` heartbeat fires fire's jobs on
//! their intervals; the jobs (`securities::sync_job`, `fx::sync_job`,
//! `pipeline::cycle_job`) keep the tables current from live broker data and
//! run the AI pipeline over its workspace. This level is deliberately `ibapi`-free:
//! jobs speak only to the `Broker` seam (`src/broker`) and fire's own types,
//! which is what keeps fire broker-agnostic and testable. It places no orders.
//!
//! # Authentication
//! Authentication is IB Gateway's job, not this program's. You log into
//! IB Gateway with your IBKR credentials (+ 2FA) and enable API access
//! (Configure → API → Settings: enable "Enable ActiveX and Socket Clients",
//! trust 127.0.0.1, disable "Read-Only API"). This program then connects to
//! that already-authenticated Gateway. There are no credentials or OAuth
//! flows inside the app — that is how the personal-account TWS API works.
//!
//! # Configuration (env, read from `.env`)
//! - `IB_GATEWAY_ADDR`  broker API socket host:port. Live IB Gateway is
//!   `127.0.0.1:4001` (default), paper `127.0.0.1:4002`; TWS uses `7496`/`7497`.
//! - `FIRE_DB`          SQLite path (default `../fire.sqlite`, one level above
//!   the repo so account data is never a candidate for committing)
//! - `WEB_ADDR`         web UI listen address (default `127.0.0.1:8090`)
//! - `FIRE_WORK`        AI pipeline workspace root (default `~/fire-work`)
//! - `FIRE_PIPELINES`   pipeline definition directory (default `pipelines/`)
//! - `FIRE_AGENT`       agent binary for pipeline sessions (default `pi`)
//! - `FIRE_STAGE_TIMEOUT_SECS`  per-agent-session time bound (default `1800`)

use std::env;
use std::time::Duration;

use fire::fx::sync_job as fx_sync_job;
use fire::pipeline;
use fire::scheduler::Scheduler;
use fire::securities::sync_job;
use fire::web;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    env_logger::init();

    let addr = env::var("IB_GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:4001".to_string());
    let db_path = env::var("FIRE_DB").unwrap_or_else(|_| "../fire.sqlite".to_string());
    let web_addr = env::var("WEB_ADDR").unwrap_or_else(|_| "127.0.0.1:8090".to_string());
    let work_root = env::var("FIRE_WORK").unwrap_or_else(|_| {
        format!(
            "{}/fire-work",
            env::var("HOME").unwrap_or_else(|_| ".".to_string())
        )
    });
    let pipelines_dir = env::var("FIRE_PIPELINES").unwrap_or_else(|_| "pipelines".to_string());
    let agent_binary = env::var("FIRE_AGENT").unwrap_or_else(|_| "pi".to_string());
    let stage_timeout = env::var("FIRE_STAGE_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(pipeline::DEFAULT_STAGE_TIMEOUT);

    let mut sched = Scheduler::new();
    sched.register(sync_job(addr.clone(), db_path.clone()))?;
    sched.register(fx_sync_job(addr.clone(), db_path.clone()))?;
    sched.register(pipeline::cycle_job(
        work_root,
        pipelines_dir,
        db_path.clone(),
        agent_binary,
        stage_timeout,
    ))?;

    // Bind first so a port clash fails fast instead of dying inside a task.
    let listener = TcpListener::bind(&web_addr).await?;
    println!("fire · web UI at http://{web_addr}");
    println!(
        "fire · heartbeat running — jobs: securities_sync (30m), fx_sync (1h), pipeline_cycle (1h). Ctrl-C to stop."
    );
    tokio::spawn(web::serve(listener, db_path, addr));

    sched.run().await?;
    Ok(())
}
