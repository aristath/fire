//! fire — the runtime.
//!
//! A single long-running process. The `scheduler` heartbeat fires fire's jobs
//! on their intervals: the data jobs (`securities::sync_job`, `fx::sync_job`)
//! keep the tables current from live broker data, and the pipeline trigger
//! (`pipelines::script_job`) spawns the price pipeline script on its interval.
//! Pipelines are code — scripts under `pipelines/` that loop, check, and
//! launch agent sessions through `pi`; this level is deliberately `ibapi`-free
//! and holds only the triggers, which is what keeps fire broker-agnostic and
//! testable. It places no orders.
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
//! - `FIRE_WORK`        pipeline workspace root (default `~/fire-work`)
//! - `FIRE_PIPELINES`   pipeline script directory, relative to the repo
//!   (default `pipelines`)
//! - `FIRE_PYTHON`      interpreter for pipeline scripts (default `python3`)
//! - `FIRE_AGENT`       agent binary for pipeline sessions (default `pi`)

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use fire::fx::sync_job as fx_sync_job;
use fire::pipelines;
use fire::scheduler::Scheduler;
use fire::securities::sync_job;
use fire::web;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    env_logger::init();

    let addr = env::var("IB_GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:4001".to_string());
    // The database path is absolutised at startup, once. A relative path
    // leaks: the scheduler hands it to pipeline scripts, the scripts hand
    // it to agent sessions, and a session resolving "../fire.sqlite" from
    // its own working directory creates an orphan database there instead
    // of writing to the real one. One absolute path, everywhere.
    let db_raw = env::var("FIRE_DB").unwrap_or_else(|_| "../fire.sqlite".to_string());
    let db_path = {
        let p = PathBuf::from(&db_raw);
        if p.is_absolute() {
            db_raw
        } else {
            std::env::current_dir()
                .map(|d| d.join(p).to_string_lossy().into_owned())
                .unwrap_or(db_raw)
        }
    };
    let web_addr = env::var("WEB_ADDR").unwrap_or_else(|_| "127.0.0.1:8090".to_string());
    let work_root = env::var("FIRE_WORK").unwrap_or_else(|_| {
        format!(
            "{}/fire-work",
            env::var("HOME").unwrap_or_else(|_| ".".to_string())
        )
    });

    // Pipelines are scripts fire spawns. Resolve their paths from the
    // executable's location (repo/target/debug/fire → repo root) so the
    // runtime works from any working directory.
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("fire"));
    let repo_root = exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let pipelines_dir =
        repo_root.join(env::var("FIRE_PIPELINES").unwrap_or_else(|_| "pipelines".to_string()));
    let python = env::var("FIRE_PYTHON").unwrap_or_else(|_| "python3".to_string());
    let agent_binary = env::var("FIRE_AGENT").unwrap_or_else(|_| "pi".to_string());
    let fire_mcp = exe
        .parent()
        .map(|p| p.join("fire-mcp"))
        .unwrap_or_else(|| PathBuf::from("fire-mcp"));

    let mut sched = Scheduler::new();
    sched.register(sync_job(addr.clone(), db_path.clone()))?;
    sched.register(fx_sync_job(addr.clone(), db_path.clone()))?;
    sched.register(pipelines::script_job(
        "price_pipeline",
        Duration::from_secs(30 * 60),
        python.clone(),
        pipelines_dir.join("price.py"),
        vec![
            ("FIRE_DB".to_string(), db_path.clone()),
            ("FIRE_WORK".to_string(), work_root.clone()),
            (
                "FIRE_MCP".to_string(),
                fire_mcp.to_string_lossy().into_owned(),
            ),
            ("FIRE_AGENT".to_string(), agent_binary.clone()),
        ],
    ))?;
    // The opportunity pipeline judges every stale security once every three
    // days (the script's own freshness window); the interval is how often fire
    // looks, not how often it acts — restart-safe and staggered by staleness.
    sched.register(pipelines::script_job(
        "opportunity_pipeline",
        Duration::from_secs(6 * 3600),
        python.clone(),
        pipelines_dir.join("opportunity.py"),
        vec![
            ("FIRE_DB".to_string(), db_path.clone()),
            ("FIRE_WORK".to_string(), work_root.clone()),
            (
                "FIRE_MCP".to_string(),
                fire_mcp.to_string_lossy().into_owned(),
            ),
            ("FIRE_AGENT".to_string(), agent_binary.clone()),
        ],
    ))?;
    // The conviction pipeline rates every stale security once a week (the
    // script's own freshness window); the interval is how often fire looks.
    sched.register(pipelines::script_job(
        "conviction_pipeline",
        Duration::from_secs(6 * 3600),
        python.clone(),
        pipelines_dir.join("conviction.py"),
        vec![
            ("FIRE_DB".to_string(), db_path.clone()),
            ("FIRE_WORK".to_string(), work_root.clone()),
            (
                "FIRE_MCP".to_string(),
                fire_mcp.to_string_lossy().into_owned(),
            ),
            ("FIRE_AGENT".to_string(), agent_binary.clone()),
        ],
    ))?;
    // The timing pipeline judges the moment for every stale security once a
    // day (the script's own freshness window); the interval is how often fire
    // looks. It is the most perishable judgment fire keeps.
    sched.register(pipelines::script_job(
        "timing_pipeline",
        Duration::from_secs(6 * 3600),
        python.clone(),
        pipelines_dir.join("timing.py"),
        vec![
            ("FIRE_DB".to_string(), db_path.clone()),
            ("FIRE_WORK".to_string(), work_root.clone()),
            (
                "FIRE_MCP".to_string(),
                fire_mcp.to_string_lossy().into_owned(),
            ),
            ("FIRE_AGENT".to_string(), agent_binary.clone()),
        ],
    ))?;
    // The broker picture, copied into the database on a configurable
    // heartbeat. Every read path in the app reads the database, never the
    // broker, so the app keeps working when IBKR is down or busy.
    sched.register(fire::sync::sync_job(addr.clone(), db_path.clone()))?;
    // Price history from the broker + the deterministic contrarian signal
    // recomputed from it, on a configurable heartbeat (default 6h).
    sched.register(fire::history::sync_job(addr.clone(), db_path.clone()))?;
    // The planner: what the incoming money would buy toward the ideal,
    // recomputed daily from the stored picture.
    sched.register(fire::planner::plan_job(db_path.clone()))?;
    // The executor: one trade per window from the plan, sells before buys,
    // fills confirmed from the broker — and refused entirely in research mode.
    sched.register(fire::executor::executor_job(addr.clone(), db_path.clone()))?;

    // Bind first so a port clash fails fast instead of dying inside a task.
    let listener = TcpListener::bind(&web_addr).await?;
    println!("fire · web UI at http://{web_addr}");
    println!(
        "fire · heartbeat running — jobs: broker_sync (configurable, default 5m), securities_sync (30m), fx_sync (1h), history_sync (configurable, default 6h), price_pipeline (30m), opportunity_pipeline (6h), conviction_pipeline (6h), timing_pipeline (6h), planner_plan (24h), executor (24h). Ctrl-C to stop."
    );
    tokio::spawn(web::serve(listener, db_path, addr));

    sched.run().await?;
    Ok(())
}
