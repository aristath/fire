use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::Connection;

use super::types::{PipelineDef, PipelineRunResult};

const AGENT_SESSION_PAUSE_SECS: u64 = 60;

#[derive(Clone)]
pub struct RunnerConfig {
    pub work_root: PathBuf,
    pub agent_binary: String,
    pub fire_mcp_bin: String,
    pub session_tools: String,
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct SecurityRow {
    conid: i32,
    symbol: String,
    long_name: String,
    isin: String,
    exchange: String,
    currency: String,
    venue_override: Option<String>,
    columns: HashMap<String, Option<String>>,
}

pub struct PreparedRun {
    pub pipeline_id: String,
    pub total_securities: usize,
    pub workdir_suffix: String,
    pub timeout_secs: i64,
    pub sessions: Vec<PreparedSession>,
}

pub struct PreparedSession {
    pub conid: i32,
    pub symbol: String,
    pub prompt: String,
}

fn load_universe(conn: &Connection, def: &PipelineDef) -> rusqlite::Result<Vec<SecurityRow>> {
    let mut all_columns = vec![
        "conid".to_string(),
        "symbol".to_string(),
        "long_name".to_string(),
        "isin".to_string(),
        "exchange".to_string(),
        "currency".to_string(),
        "venue_override".to_string(),
    ];
    let mut extra_columns: Vec<String> = def.expose_columns.clone();
    extra_columns.push(def.freshness_column.clone());
    extra_columns.push(def.save_kind.score_column().to_string());
    if !def.save_kind.reasoning_column().is_empty() {
        extra_columns.push(def.save_kind.reasoning_column().to_string());
    }
    extra_columns.push(def.save_kind.timestamp_column().to_string());
    if let Some(details_col) = def.save_kind.details_column() {
        extra_columns.push(details_col.to_string());
    }
    if let Some(currency_col) = def.save_kind.currency_column() {
        extra_columns.push(currency_col.to_string());
    }
    for col in &extra_columns {
        if !super::types::is_valid_column(col) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "invalid column name: {col}"
            )));
        }
    }
    for col in extra_columns {
        if !all_columns.contains(&col) {
            all_columns.push(col);
        }
    }

    let col_list = all_columns.join(", ");
    let sql = format!("SELECT {col_list} FROM securities ORDER BY symbol");
    let mut stmt = conn.prepare(&sql)?;

    let rows = stmt.query_map([], |row| {
        let mut columns = HashMap::new();
        for (i, col) in all_columns.iter().enumerate().skip(7) {
            let val: Option<String> = row.get(i)?;
            columns.insert(col.clone(), val);
        }
        Ok(SecurityRow {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            long_name: row.get(2)?,
            isin: row.get(3)?,
            exchange: row.get(4)?,
            currency: row.get(5)?,
            venue_override: row.get(6)?,
            columns,
        })
    })?;
    rows.collect()
}

fn is_stale(row: &SecurityRow, freshness_column: &str, freshness_secs: i64, now: i64) -> bool {
    match row.columns.get(freshness_column) {
        Some(Some(ts_str)) => match ts_str.parse::<i64>() {
            Ok(ts) => (now - ts) > freshness_secs,
            Err(_) => true,
        },
        _ => true,
    }
}

fn build_security_json(row: &SecurityRow) -> String {
    let venue = row.venue_override.as_deref().unwrap_or(&row.exchange);
    serde_json::json!({
        "conid": row.conid,
        "symbol": row.symbol,
        "name": row.long_name,
        "isin": row.isin,
        "venue": venue,
        "currency": row.currency,
    })
    .to_string()
}

fn build_beliefs(row: &SecurityRow, expose_columns: &[String]) -> String {
    if expose_columns.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    for col in expose_columns {
        let val = row
            .columns
            .get(col)
            .and_then(|v| v.as_deref())
            .unwrap_or("none");
        parts.push(format!("{col}: {val}"));
    }
    parts.join("\n")
}

fn build_previous(row: &SecurityRow, def: &PipelineDef) -> String {
    let score_col = def.save_kind.score_column();
    let reasoning_col = def.save_kind.reasoning_column();
    let ts_col = def.save_kind.timestamp_column();

    let score = row
        .columns
        .get(score_col)
        .and_then(|v| v.as_deref())
        .unwrap_or("none");
    let reasoning = if reasoning_col.is_empty() {
        ""
    } else {
        row.columns
            .get(reasoning_col)
            .and_then(|v| v.as_deref())
            .unwrap_or("")
    };
    let ts = row
        .columns
        .get(ts_col)
        .and_then(|v| v.as_deref())
        .unwrap_or("none");

    if score == "none" {
        "none — this is the first judgment".to_string()
    } else {
        format!("as of {ts}, score {score} — \"{reasoning}\"")
    }
}

fn build_prompt(row: &SecurityRow, def: &PipelineDef, fire_mcp_bin: &str) -> String {
    let security = build_security_json(row);
    let beliefs = build_beliefs(row, &def.expose_columns);
    let previous = if def.include_previous {
        build_previous(row, def)
    } else {
        String::new()
    };

    def.prompt_template
        .replace("{{security}}", &security)
        .replace("{{beliefs}}", &beliefs)
        .replace("{{previous}}", &previous)
        .replace("{{save_cmd}}", fire_mcp_bin)
}

pub fn prepare_run(
    conn: &Connection,
    def: &PipelineDef,
    fire_mcp_bin: &str,
) -> Result<PreparedRun, String> {
    let now = now_secs();
    let rows = load_universe(conn, def).map_err(|e| format!("load universe: {e}"))?;
    let total = rows.len();

    let sessions: Vec<PreparedSession> = rows
        .iter()
        .filter(|r| is_stale(r, &def.freshness_column, def.freshness_secs, now))
        .map(|r| PreparedSession {
            conid: r.conid,
            symbol: r.symbol.clone(),
            prompt: build_prompt(r, def, fire_mcp_bin),
        })
        .collect();

    Ok(PreparedRun {
        pipeline_id: def.id.clone(),
        total_securities: total,
        workdir_suffix: def.workdir_suffix.clone(),
        timeout_secs: def.timeout_secs,
        sessions,
    })
}

async fn launch_session(
    config: &RunnerConfig,
    conid: i32,
    symbol: &str,
    prompt: &str,
    workdir_suffix: &str,
    timeout_secs: i64,
) -> Result<(), String> {
    let mut workdir = config.work_root.join("securities").join(conid.to_string());
    if !workdir_suffix.is_empty() {
        workdir = workdir.join(workdir_suffix);
    }
    std::fs::create_dir_all(&workdir).map_err(|e| format!("mkdir {workdir:?}: {e}"))?;

    let mut cmd = tokio::process::Command::new(&config.agent_binary);
    cmd.arg("--print")
        .arg("--tools")
        .arg(&config.session_tools)
        .arg(prompt)
        .current_dir(&workdir);

    let result = tokio::time::timeout(Duration::from_secs(timeout_secs as u64), cmd.output()).await;

    match result {
        Ok(Ok(output)) => {
            if output.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(format!(
                    "conid {conid} ({symbol}): session exited {}: {}",
                    output.status,
                    &stderr[stderr.len().saturating_sub(400)..]
                ))
            }
        }
        Ok(Err(e)) => Err(format!("conid {conid} ({symbol}): spawn failed: {e}")),
        Err(_) => Err(format!(
            "conid {conid} ({symbol}): session timed out after {timeout_secs}s"
        )),
    }
}

pub async fn execute_run(config: &RunnerConfig, prepared: &PreparedRun) -> PipelineRunResult {
    let mut launched = 0;
    let mut failed = 0;

    for (index, session) in prepared.sessions.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_secs(AGENT_SESSION_PAUSE_SECS)).await;
        }
        match launch_session(
            config,
            session.conid,
            &session.symbol,
            &session.prompt,
            &prepared.workdir_suffix,
            prepared.timeout_secs,
        )
        .await
        {
            Ok(()) => {
                launched += 1;
                eprintln!(
                    "pipeline {}: conid {} ({}): session finished",
                    prepared.pipeline_id, session.conid, session.symbol
                );
            }
            Err(e) => {
                failed += 1;
                eprintln!("pipeline {}: {e}", prepared.pipeline_id);
            }
        }
    }

    PipelineRunResult {
        pipeline_id: prepared.pipeline_id.clone(),
        total_securities: prepared.total_securities,
        stale_securities: prepared.sessions.len(),
        sessions_launched: launched,
        sessions_failed: failed,
    }
}

pub async fn run_pipeline(
    db_path: &str,
    def: &PipelineDef,
    config: &RunnerConfig,
) -> Result<PipelineRunResult, String> {
    let prepared = {
        let conn = Connection::open(db_path).map_err(|e| format!("open db: {e}"))?;
        prepare_run(&conn, def, &config.fire_mcp_bin)?
    };
    Ok(execute_run(config, &prepared).await)
}
