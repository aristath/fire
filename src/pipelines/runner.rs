use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::Connection;

use super::types::{is_valid_column, PipelineDef, PipelineRunResult, RunningInfo, VALID_COLUMNS};

const AGENT_SESSION_PAUSE_SECS: u64 = 60;

static RUNNING_STATE: Mutex<Option<RunningInfo>> = Mutex::new(None);

pub fn get_running_state() -> Option<RunningInfo> {
    RUNNING_STATE.lock().ok()?.clone()
}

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

fn find_template_columns(template: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            let name = after_open[..end].trim();
            if is_valid_column(name) && !cols.contains(&name.to_string()) {
                cols.push(name.to_string());
            }
            rest = &after_open[end + 2..];
        } else {
            break;
        }
    }
    cols
}

fn load_universe(conn: &Connection, def: &PipelineDef) -> rusqlite::Result<Vec<SecurityRow>> {
    let mut all_columns: Vec<String> = Vec::new();

    let mut needed: Vec<String> = def.expose_columns.clone();
    needed.push(def.freshness_column.clone());
    needed.extend(find_template_columns(&def.prompt_template));
    needed.push("conid".to_string());
    needed.push("symbol".to_string());

    for col in &needed {
        if !is_valid_column(col) {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "invalid column name: {col}"
            )));
        }
        if !all_columns.contains(col) {
            all_columns.push(col.clone());
        }
    }

    let col_list = all_columns.join(", ");
    let sql = format!("SELECT {col_list} FROM securities ORDER BY symbol");
    let mut stmt = conn.prepare(&sql)?;

    let rows = stmt.query_map([], |row| {
        let mut columns = HashMap::new();
        for (i, col) in all_columns.iter().enumerate() {
            let val: Option<String> = match row.get::<_, rusqlite::types::Value>(i)? {
                rusqlite::types::Value::Text(s) => Some(s),
                rusqlite::types::Value::Integer(n) => Some(n.to_string()),
                rusqlite::types::Value::Real(f) => Some(f.to_string()),
                rusqlite::types::Value::Null | rusqlite::types::Value::Blob(_) => None,
            };
            columns.insert(col.clone(), val);
        }
        Ok(SecurityRow { columns })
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

fn column_value(row: &SecurityRow, col: &str) -> String {
    row.columns
        .get(col)
        .and_then(|v| v.as_deref())
        .unwrap_or("")
        .to_string()
}

fn build_prompt(row: &SecurityRow, def: &PipelineDef, fire_mcp_bin: &str) -> String {
    let mut prompt = def.prompt_template.clone();

    for col in VALID_COLUMNS {
        let placeholder = format!("{{{{{col}}}}}");
        if !prompt.contains(&placeholder) {
            continue;
        }
        let value = if def.expose_columns.iter().any(|c| c == col) {
            column_value(row, col)
        } else {
            "(not exposed)".to_string()
        };
        prompt = prompt.replace(&placeholder, &value);
    }

    prompt.replace("{{save_cmd}}", fire_mcp_bin)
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
        .map(|r| {
            let conid = column_value(r, "conid").parse::<i32>().unwrap_or(0);
            let symbol = column_value(r, "symbol");
            PreparedSession {
                conid,
                symbol: symbol.clone(),
                prompt: build_prompt(r, def, fire_mcp_bin),
            }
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
        if let Ok(mut state) = RUNNING_STATE.lock() {
            *state = Some(RunningInfo {
                pipeline_id: prepared.pipeline_id.clone(),
                symbol: session.symbol.clone(),
                conid: session.conid,
            });
        }
        let result = launch_session(
            config,
            session.conid,
            &session.symbol,
            &session.prompt,
            &prepared.workdir_suffix,
            prepared.timeout_secs,
        )
        .await;
        if let Ok(mut state) = RUNNING_STATE.lock() {
            *state = None;
        }
        match result {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn def() -> PipelineDef {
        PipelineDef {
            id: "conviction".into(),
            enabled: true,
            prompt_template: "Judge {{symbol}} ({{conid}}) — {{save_cmd}}".into(),
            freshness_column: "conviction_updated_at".into(),
            freshness_secs: 604_800,
            timeout_secs: 60,
            interval_secs: 21_600,
            expose_columns: vec!["conid".into(), "symbol".into()],
            workdir_suffix: String::new(),
        }
    }

    fn conn_with_one_stale_security() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::securities::ensure(&conn).unwrap();
        conn.execute(
            "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id,
                conviction_score, conviction_updated_at)
             VALUES (1, 'ACME', 'XX0000000000', 'Acme Corp', 'STK', 'Tech', 'Software', '',
                'COMMON', 'HEX', 'EUR', 'EET', NULL, NULL),
                    (2, 'BIND', 'XX0000000001', 'Bind Oyj', 'STK', 'Tech', 'Software', '',
                'COMMON', 'HEX', 'EUR', 'EET', 0.7, ?1)",
            rusqlite::params![now_secs()],
        )
        .unwrap();
        conn
    }

    #[test]
    fn integer_columns_load_and_null_freshness_is_stale() {
        let conn = conn_with_one_stale_security();
        let run = prepare_run(&conn, &def(), "/bin/fire-mcp").unwrap();
        assert_eq!(run.total_securities, 2);
        assert_eq!(run.sessions.len(), 1, "only the unscored security is stale");
        assert_eq!(run.sessions[0].conid, 1);
        assert_eq!(run.sessions[0].symbol, "ACME");
        assert!(
            run.sessions[0].prompt.contains("Judge ACME (1)"),
            "prompt: {}",
            run.sessions[0].prompt
        );
        assert!(run.sessions[0].prompt.contains("/bin/fire-mcp"));
    }
}
