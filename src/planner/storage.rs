use super::constants::*;
use super::types::*;
use crate::settings;
use rusqlite::{params, Connection};

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS planner_plan (
    conid       INTEGER PRIMARY KEY,
    amount_eur  REAL    NOT NULL,
    fallback    INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    quantity    REAL,
    rank        INTEGER NOT NULL DEFAULT 0,
    reason      TEXT    NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS planner_sells (
    conid       INTEGER PRIMARY KEY,
    quantity    REAL    NOT NULL,
    reason      TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL,
    rank        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS position_state (
    conid            INTEGER PRIMARY KEY,
    scaleout_stage   INTEGER NOT NULL DEFAULT 0,
    last_entry_ts    INTEGER,
    last_entry_price REAL,
    tranche_stage    INTEGER NOT NULL DEFAULT 0
);",
    )?;
    for stmt in [
        "ALTER TABLE planner_plan ADD COLUMN quantity REAL",
        "ALTER TABLE planner_plan ADD COLUMN rank INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE planner_plan ADD COLUMN reason TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE planner_sells ADD COLUMN rank INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE position_state ADD COLUMN tranche_stage INTEGER NOT NULL DEFAULT 0",
    ] {
        if let Err(e) = conn.execute_batch(stmt) {
            if !e.to_string().contains("duplicate column name") {
                return Err(e);
            }
        }
    }
    Ok(())
}

pub fn load_plan(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanBuy>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.amount_eur, p.fallback, p.updated_at, p.quantity, p.reason
         FROM planner_plan p JOIN securities s ON s.conid = p.conid
         ORDER BY p.rank ASC, p.conid ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredPlanBuy {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            amount_eur: row.get(2)?,
            fallback: row.get::<_, i64>(3)? != 0,
            updated_at: row.get(4)?,
            quantity: row.get(5)?,
            reason: row.get(6)?,
        })
    })?;
    rows.collect()
}

pub fn load_sells(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanSell>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.quantity, p.reason, p.updated_at
         FROM planner_sells p JOIN securities s ON s.conid = p.conid
         ORDER BY p.rank ASC, p.conid ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let reason: String = row.get(3)?;
        let reason = SellReason::parse(&reason).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                format!("unknown sell reason {reason:?}").into(),
            )
        })?;
        Ok(StoredPlanSell {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            quantity: row.get(2)?,
            reason,
            updated_at: row.get(4)?,
        })
    })?;
    rows.collect()
}

pub fn load_position_states(conn: &Connection) -> rusqlite::Result<Vec<PositionState>> {
    let mut stmt = conn.prepare(
        "SELECT conid, scaleout_stage, last_entry_ts, last_entry_price, tranche_stage FROM position_state",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PositionState {
            conid: row.get(0)?,
            scaleout_stage: row.get(1)?,
            last_entry_ts: row.get(2)?,
            last_entry_price: row.get(3)?,
            tranche_stage: row.get(4)?,
        })
    })?;
    rows.collect()
}

pub fn upsert_position_state(conn: &Connection, state: &PositionState) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO position_state (conid, scaleout_stage, last_entry_ts, last_entry_price, tranche_stage)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conid) DO UPDATE SET
            scaleout_stage=excluded.scaleout_stage,
            last_entry_ts=excluded.last_entry_ts,
            last_entry_price=excluded.last_entry_price,
            tranche_stage=excluded.tranche_stage",
        params![
            state.conid,
            state.scaleout_stage,
            state.last_entry_ts,
            state.last_entry_price,
            state.tranche_stage
        ],
    )?;
    Ok(())
}

pub fn param_f64(conn: &Connection, key: &str, default: f64) -> f64 {
    settings::get(conn, key)
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(default)
}

pub fn param_i64(conn: &Connection, key: &str, default: i64) -> i64 {
    settings::get(conn, key)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(default)
}

pub fn prune_removed_settings(conn: &Connection) -> rusqlite::Result<()> {
    for key in [
        "planner_timing_contrarian_weight",
        "planner_priority_contrarian_weight_pct",
    ] {
        conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    }
    Ok(())
}

pub fn params_from(conn: &Connection) -> PlanParams {
    let p = PlanParams::default();
    PlanParams {
        min_trade_eur: param_f64(conn, settings::PLANNER_MIN_TRADE, p.min_trade_eur),
        max_position_pct: param_f64(conn, MAX_POSITION_PCT, p.max_position_pct),
        fee_fixed_eur: param_f64(conn, FEE_FIXED_EUR, p.fee_fixed_eur),
        fee_pct: param_f64(conn, FEE_PCT, p.fee_pct * 100.0) / 100.0,
        min_opp_score: param_f64(conn, MIN_OPP_SCORE, p.min_opp_score),
        entry_t1_dd: param_f64(conn, ENTRY_T1_DD, p.entry_t1_dd),
        entry_t2_dd: param_f64(conn, ENTRY_T2_DD, p.entry_t2_dd),
        entry_t3_dd: param_f64(conn, ENTRY_T3_DD, p.entry_t3_dd),
        addon_threshold: param_f64(conn, ADDON_THRESHOLD, p.addon_threshold),
        core_min_score: param_f64(conn, CORE_MIN_SCORE, p.core_min_score),
        core_min_dip: param_f64(conn, CORE_MIN_DIP, p.core_min_dip),
        lot_standard_max_pct: param_f64(conn, LOT_STANDARD_MAX_PCT, p.lot_standard_max_pct),
        lot_coarse_max_pct: param_f64(conn, LOT_COARSE_MAX_PCT, p.lot_coarse_max_pct),
        coarse_max_new_lots: param_f64(conn, COARSE_MAX_NEW_LOTS, p.coarse_max_new_lots),
        cooldown_enabled: settings::get(conn, COOLDOWN_ENABLED)
            .map(|v| !v.is_empty() && v != "0")
            .unwrap_or(p.cooldown_enabled),
        opp_cooloff_days: param_i64(conn, OPP_COOLOFF_DAYS, p.opp_cooloff_days),
        core_cooloff_days: param_i64(conn, CORE_COOLOFF_DAYS, p.core_cooloff_days),
        same_side_cooloff_days: param_i64(conn, SAME_SIDE_COOLOFF_DAYS, p.same_side_cooloff_days),
        max_opp_buys: param_i64(conn, MAX_OPP_BUYS, p.max_opp_buys as i64).max(0) as usize,
        max_new_opp_buys: param_i64(conn, MAX_NEW_OPP_BUYS, p.max_new_opp_buys as i64).max(0)
            as usize,
        fallback_wait_days: param_i64(conn, FALLBACK_DAYS, p.fallback_wait_days),
        max_funding_position_pct: param_f64(
            conn,
            MAX_FUNDING_POSITION_PCT,
            p.max_funding_position_pct,
        ),
        funding_conviction_floor: param_f64(
            conn,
            FUNDING_CONVICTION_FLOOR,
            p.funding_conviction_floor,
        ),
        funding_conviction_bias: param_f64(
            conn,
            FUNDING_CONVICTION_BIAS,
            p.funding_conviction_bias,
        ),
        balance_buffer_eur: param_f64(conn, BALANCE_BUFFER_EUR, p.balance_buffer_eur),
        time_stop_days: param_i64(conn, TIME_STOP_DAYS, p.time_stop_days),
        scaleout_max_timing: param_f64(conn, SCALEOUT_MAX_TIMING, p.scaleout_max_timing),
        scaleout_gain_1_pct: param_f64(conn, SCALEOUT_GAIN_1_PCT, p.scaleout_gain_1_pct),
        scaleout_gain_2_pct: param_f64(conn, SCALEOUT_GAIN_2_PCT, p.scaleout_gain_2_pct),
        scaleout_tranche_pct: param_f64(conn, SCALEOUT_TRANCHE_PCT, p.scaleout_tranche_pct),
        time_stop_max_gain_pct: param_f64(conn, TIME_STOP_MAX_GAIN_PCT, p.time_stop_max_gain_pct),
        manual_timing_step: param_f64(conn, MANUAL_TIMING_STEP, p.manual_timing_step),
        manual_weight_step: param_f64(conn, MANUAL_WEIGHT_STEP, p.manual_weight_step),
        manual_sell_step: param_f64(conn, MANUAL_SELL_STEP, p.manual_sell_step),
        coarse_stack_score: param_f64(conn, COARSE_STACK_SCORE, p.coarse_stack_score),
        priority_score_weight_pct: param_f64(
            conn,
            PRIORITY_SCORE_WEIGHT_PCT,
            p.priority_score_weight_pct,
        ),
        horizon_months: param_f64(conn, HORIZON_MONTHS, p.horizon_months),
        anomaly_multiple: param_f64(conn, ANOMALY_MULTIPLE, p.anomaly_multiple),
        anomaly_window_days: param_i64(conn, ANOMALY_WINDOW_DAYS, p.anomaly_window_days),
    }
}

pub fn load_last_trades(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, LastTrade>> {
    let mut stmt = conn.prepare("SELECT conid, side, MAX(filled_at) FROM trades GROUP BY conid")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i32>(0)?,
            LastTrade {
                buy: row.get::<_, String>(1)? == "buy",
                ts: row.get(2)?,
            },
        ))
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn load_closes30_avg(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, (f64, i64)>> {
    let mut out = std::collections::HashMap::new();
    let mut ids = conn.prepare("SELECT DISTINCT conid FROM price_history")?;
    let conids: Vec<i32> = ids
        .query_map([], |r| r.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    drop(ids);
    for conid in conids {
        let mut stmt = conn.prepare(
            "SELECT AVG(close), COUNT(*) FROM (
                SELECT close FROM price_history WHERE conid = ?1 ORDER BY day DESC LIMIT 30
            )",
        )?;
        let (avg, count): (Option<f64>, i64) =
            stmt.query_row(params![conid], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if let Some(avg) = avg {
            out.insert(conid, (avg, count));
        }
    }
    Ok(out)
}
