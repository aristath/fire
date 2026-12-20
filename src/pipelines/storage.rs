use rusqlite::{params, Connection};

use super::types::{PipelineDef, SaveKind};

const CONVICTION_PROMPT: &str = include_str!("prompts/conviction.txt");
const OPPORTUNITY_PROMPT: &str = include_str!("prompts/opportunity.txt");
const TIMING_PROMPT: &str = include_str!("prompts/timing.txt");

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pipelines (
    id                TEXT PRIMARY KEY,
    enabled           INTEGER NOT NULL DEFAULT 1,
    prompt_template   TEXT NOT NULL,
    freshness_column  TEXT NOT NULL,
    freshness_secs    INTEGER NOT NULL,
    timeout_secs      INTEGER NOT NULL,
    interval_secs     INTEGER NOT NULL,
    save_kind         TEXT NOT NULL,
    expose_columns    TEXT NOT NULL DEFAULT '',
    include_previous  INTEGER NOT NULL DEFAULT 0,
    workdir_suffix    TEXT NOT NULL DEFAULT '',
    last_run_at       INTEGER,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
);";

const MIGRATIONS: [&str; 1] = ["ALTER TABLE pipelines ADD COLUMN last_run_at INTEGER"];

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    for migration in MIGRATIONS {
        if let Err(e) = conn.execute_batch(migration) {
            let msg = e.to_string();
            if !msg.contains("duplicate column name") {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn row_to_def(row: &rusqlite::Row) -> rusqlite::Result<PipelineDef> {
    let save_kind_str: String = row.get(7)?;
    let save_kind = SaveKind::parse(&save_kind_str).unwrap_or(SaveKind::Conviction);
    let expose_str: String = row.get(8)?;
    let expose_columns: Vec<String> = if expose_str.is_empty() {
        Vec::new()
    } else {
        expose_str
            .split(',')
            .map(|s| s.trim().to_string())
            .collect()
    };
    Ok(PipelineDef {
        id: row.get(0)?,
        enabled: row.get::<_, i64>(1)? != 0,
        prompt_template: row.get(2)?,
        freshness_column: row.get(3)?,
        freshness_secs: row.get(4)?,
        timeout_secs: row.get(5)?,
        interval_secs: row.get(6)?,
        save_kind,
        expose_columns,
        include_previous: row.get::<_, i64>(9)? != 0,
        workdir_suffix: row.get(10)?,
    })
}

pub fn load_def(conn: &Connection, id: &str) -> rusqlite::Result<Option<PipelineDef>> {
    let mut stmt = conn.prepare(
        "SELECT id, enabled, prompt_template, freshness_column, freshness_secs,
                timeout_secs, interval_secs, save_kind, expose_columns,
                include_previous, workdir_suffix
         FROM pipelines WHERE id = ?1",
    )?;
    let mut rows = stmt.query_map(params![id], row_to_def)?;
    match rows.next() {
        Some(row) => Ok(Some(row?)),
        None => Ok(None),
    }
}

pub fn load_enabled_defs(conn: &Connection) -> rusqlite::Result<Vec<PipelineDef>> {
    let mut stmt = conn.prepare(
        "SELECT id, enabled, prompt_template, freshness_column, freshness_secs,
                timeout_secs, interval_secs, save_kind, expose_columns,
                include_previous, workdir_suffix
         FROM pipelines WHERE enabled = 1 ORDER BY id",
    )?;
    let rows = stmt.query_map([], row_to_def)?;
    rows.collect()
}

pub fn load_due_defs(conn: &Connection, now: i64) -> rusqlite::Result<Vec<PipelineDef>> {
    let mut stmt = conn.prepare(
        "SELECT id, enabled, prompt_template, freshness_column, freshness_secs,
                timeout_secs, interval_secs, save_kind, expose_columns,
                include_previous, workdir_suffix
         FROM pipelines
         WHERE enabled = 1
           AND (last_run_at IS NULL OR (last_run_at + interval_secs) <= ?1)
         ORDER BY id",
    )?;
    let rows = stmt.query_map(params![now], row_to_def)?;
    rows.collect()
}

pub fn mark_run(conn: &Connection, id: &str, timestamp: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE pipelines SET last_run_at = ?2 WHERE id = ?1",
        params![id, timestamp],
    )?;
    Ok(())
}

pub fn load_all_defs(conn: &Connection) -> rusqlite::Result<Vec<PipelineDef>> {
    let mut stmt = conn.prepare(
        "SELECT id, enabled, prompt_template, freshness_column, freshness_secs,
                timeout_secs, interval_secs, save_kind, expose_columns,
                include_previous, workdir_suffix
         FROM pipelines ORDER BY id",
    )?;
    let rows = stmt.query_map([], row_to_def)?;
    rows.collect()
}

pub fn load_all_statuses(conn: &Connection) -> rusqlite::Result<Vec<super::types::PipelineStatus>> {
    let mut stmt = conn.prepare(
        "SELECT id, enabled, prompt_template, freshness_column, freshness_secs,
                timeout_secs, interval_secs, save_kind, expose_columns,
                include_previous, workdir_suffix, last_run_at
         FROM pipelines ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        let def = row_to_def(row)?;
        let last_run_at: Option<i64> = row.get(11)?;
        Ok(super::types::PipelineStatus { def, last_run_at })
    })?;
    rows.collect()
}

pub fn reset_run(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE pipelines SET last_run_at = NULL WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

pub fn save_def(conn: &Connection, def: &PipelineDef) -> rusqlite::Result<()> {
    let now = now_secs();
    let expose_str = def.expose_columns.join(",");
    conn.execute(
        "INSERT INTO pipelines (id, enabled, prompt_template, freshness_column,
                                freshness_secs, timeout_secs, interval_secs,
                                save_kind, expose_columns, include_previous,
                                workdir_suffix, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
         ON CONFLICT(id) DO UPDATE SET
            enabled = excluded.enabled,
            prompt_template = excluded.prompt_template,
            freshness_column = excluded.freshness_column,
            freshness_secs = excluded.freshness_secs,
            timeout_secs = excluded.timeout_secs,
            interval_secs = excluded.interval_secs,
            save_kind = excluded.save_kind,
            expose_columns = excluded.expose_columns,
            include_previous = excluded.include_previous,
            workdir_suffix = excluded.workdir_suffix,
            updated_at = excluded.updated_at",
        params![
            def.id,
            def.enabled as i64,
            def.prompt_template,
            def.freshness_column,
            def.freshness_secs,
            def.timeout_secs,
            def.interval_secs,
            def.save_kind.as_str(),
            expose_str,
            def.include_previous as i64,
            def.workdir_suffix,
            now,
        ],
    )?;
    Ok(())
}

pub fn seed_defaults(conn: &Connection) -> rusqlite::Result<()> {
    let defaults = vec![
        PipelineDef {
            id: "conviction".to_string(),
            enabled: true,
            prompt_template: CONVICTION_PROMPT.to_string(),
            freshness_column: "conviction_updated_at".to_string(),
            freshness_secs: 7 * 24 * 3600,
            timeout_secs: 3600,
            interval_secs: 6 * 3600,
            save_kind: SaveKind::Conviction,
            expose_columns: vec![],
            include_previous: false,
            workdir_suffix: String::new(),
        },
        PipelineDef {
            id: "opportunity".to_string(),
            enabled: true,
            prompt_template: OPPORTUNITY_PROMPT.to_string(),
            freshness_column: "opportunity_fetched_at".to_string(),
            freshness_secs: 72 * 3600,
            timeout_secs: 3600,
            interval_secs: 6 * 3600,
            save_kind: SaveKind::Opportunity,
            expose_columns: vec![],
            include_previous: false,
            workdir_suffix: String::new(),
        },
        PipelineDef {
            id: "timing".to_string(),
            enabled: true,
            prompt_template: TIMING_PROMPT.to_string(),
            freshness_column: "timing_as_of".to_string(),
            freshness_secs: 24 * 3600,
            timeout_secs: 3600,
            interval_secs: 6 * 3600,
            save_kind: SaveKind::Timing,
            expose_columns: vec![
                "conviction_score".to_string(),
                "conviction_rationale".to_string(),
                "conviction_updated_at".to_string(),
                "opportunity_score".to_string(),
                "opportunity_reasoning".to_string(),
                "opportunity_fetched_at".to_string(),
                "contrarian_score".to_string(),
                "contrarian_bundle".to_string(),
                "contrarian_computed_at".to_string(),
                "position_quantity".to_string(),
                "position_average_cost".to_string(),
                "position_market_price".to_string(),
                "position_currency".to_string(),
                "timing_score".to_string(),
                "timing_reasoning".to_string(),
                "timing_as_of".to_string(),
            ],
            include_previous: true,
            workdir_suffix: "timing".to_string(),
        },
    ];
    for def in &defaults {
        if load_def(conn, &def.id)?.is_none() {
            save_def(conn, def)?;
        }
    }
    Ok(())
}
