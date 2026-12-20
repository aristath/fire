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

    if config::fire_home().exists() && !config::db_path().exists() {
        return Err(format!(
            "the database {} is gone — restore it from backup; fire will not start empty",
            config::db_path().display()
        )
        .into());
    }
    config::ensure_home()?;
    let db_path = config::db_path().to_string_lossy().into_owned();
    let mut conn = Connection::open(&db_path)?;
    config::harden_db(std::path::Path::new(&db_path))
        .map_err(|e| format!("could not harden the database: {e}"))?;
    settings::ensure_schema(&conn)?;
    let repo = config::repo_root();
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
    fire::planner::prune_removed_settings(&conn)
        .map_err(|e| format!("could not prune removed settings: {e}"))?;
    fire::executor::prune_removed_settings(&conn)
        .map_err(|e| format!("could not prune removed settings: {e}"))?;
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
    sched.register(fire::sync::sync_job(addr.clone(), db_path.clone()))?;
    sched.register(fire::history::sync_job(addr.clone(), db_path.clone()))?;
    sched.register(fire::planner::plan_job(db_path.clone()))?;
    sched.register(fire::executor::executor_job(addr.clone(), db_path.clone()))?;

    let listener = TcpListener::bind(&web_addr).await?;
    println!("fire · web UI at http://{web_addr}");
    println!(
        "fire · heartbeat running — jobs: broker_sync (configurable, default 5m), securities_sync (30m), fx_sync (1h), history_sync (configurable, default 6h), price_pipeline (30m), opportunity_pipeline (6h), conviction_pipeline (6h), timing_pipeline (6h), planner_plan (configurable), executor (configurable). Ctrl-C to stop."
    );
    tokio::spawn(web::serve(listener, db_path.clone(), addr));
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
