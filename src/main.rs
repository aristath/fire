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
//! # Configuration
//!
//! Every address, path, binary and credential lives in the settings table
//! under `~/.fire`, read and edited through the settings UI — see
//! `fire::config` and `docs/design/config-and-secrets.md`. Nothing arrives as
//! a launch-time environment variable.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use fire::config;
use fire::fx::sync_job as fx_sync_job;
use fire::pipelines;
use fire::scheduler::Scheduler;
use fire::securities::sync_job;
use fire::settings;
use fire::web;
use rusqlite::Connection;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();

    // Everything the runtime needs is configured in the settings table,
    // under ~/.fire; nothing arrives as a launch-time environment variable.
    // A missing database is a loss, not a fresh install: fire refuses to
    // boot into an empty world that would look like zero holdings.
    if config::fire_home().exists() && !config::db_path().exists() {
        return Err(format!(
            "the database {} is gone — restore it from backup; fire will not start empty",
            config::db_path().display()
        )
        .into());
    }
    // The home — database and work dir — exists before anything opens it.
    config::ensure_home()?;
    let db_path = config::db_path().to_string_lossy().into_owned();
    let mut conn = Connection::open(&db_path)?;
    // The database holds every credential in plaintext: owner-only, like the
    // generated gateway env file. After the open, because a fresh home
    // creates the file at the umask.
    config::harden_db(std::path::Path::new(&db_path))
        .map_err(|e| format!("could not harden the database: {e}"))?;
    settings::ensure_schema(&conn)?;
    // A one-time import: credentials that still live only in the legacy
    // .env files move into the settings table, and only where the table is
    // silent. After the import the files are vestigial.
    let repo = config::repo_root();
    // The import is a convenience, not a precondition: an unreadable legacy
    // file is skipped silently, but a failure to STORE what was read stops
    // the boot — the next step rewrites the same file from the database.
    // The import reads the very file the next step rewrites from the
    // database: if the import could not store what it read, overwriting is
    // credential destruction. Boot refuses in that case.
    let outcome = config::import_legacy(
        &mut conn,
        &repo.join(".env"),
        &repo.join("deploy").join("ib-gateway").join(".env"),
    )
    .map_err(|e| format!("legacy import failed: {e}"))?;
    if outcome.imported > 0 {
        eprintln!(
            "config: imported {} legacy values into the settings table",
            outcome.imported
        );
    }
    // The planner's blend knobs went away with the blend itself: any stored
    // rows are dead keys and are removed so the table holds only live settings.
    fire::planner::prune_removed_settings(&conn)
        .map_err(|e| format!("could not prune removed settings: {e}"))?;
    fire::executor::prune_removed_settings(&conn)
        .map_err(|e| format!("could not prune removed settings: {e}"))?;
    // The gateway container's env file is regenerated from the database on
    // every start, so file and database can never disagree. Failure here is
    // fatal on purpose: fire ships inside the repository, and a boot from
    // anywhere else cannot know where the container's credentials live.
    // A file whose secrets live in files fire cannot read: the pointer is
    // the only copy, so boot leaves it alone instead of overwriting it.
    let gateway_env = config::gateway_env_path();
    if config::file_protects_secrets(
        &gateway_env,
        &config::ibkr_password(&conn),
        &config::totp_secret(&conn),
    ) {
        eprintln!(
            "config: the gateway env file holds secrets the database does not — \
             leaving it untouched; enter the values in the settings UI"
        );
    } else {
        config::materialize_gateway_env(&conn, &gateway_env)
            .map_err(|e| format!("could not write the gateway env file: {e}"))?;
    }
    let addr = config::gateway_addr(&conn);
    let web_addr = config::web_addr(&conn);
    let work_root = config::work_dir(&conn);
    let pipelines_dir = config::pipelines_dir(&conn);
    let python = config::python_bin(&conn);
    let agent_binary = config::agent_bin(&conn);
    drop(conn);

    // Pipelines are scripts fire spawns; the binary beside this one serves
    // their writes.
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("fire"));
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
        "fire · heartbeat running — jobs: broker_sync (configurable, default 5m), securities_sync (30m), fx_sync (1h), history_sync (configurable, default 6h), price_pipeline (30m), opportunity_pipeline (6h), conviction_pipeline (6h), timing_pipeline (6h), planner_plan (configurable), executor (configurable). Ctrl-C to stop."
    );
    tokio::spawn(web::serve(listener, db_path.clone(), addr));
    // A recreate that failed at save time gets its retry here — after the
    // bind, so a hung docker daemon can never keep the UI from coming up.
    let retry_path = db_path.clone();
    tokio::task::spawn_blocking(move || {
        let Ok(conn) = Connection::open(&retry_path) else {
            eprintln!("config: could not open the database for the pending recreate retry");
            return;
        };
        if let Err(e) = config::retry_pending_recreate(&conn, &config::gateway_env_path()) {
            eprintln!("config: pending gateway recreate failed: {e}");
        }
    });

    sched.run().await?;
    Ok(())
}
