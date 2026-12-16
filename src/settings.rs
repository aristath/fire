//! The `settings` table — fire's editable assumptions, as key-value rows.
//!
//! Deliberately small: the keys fire actually reads today, with their defaults
//! beside them. A setting is a number the user states (their deposit, their
//! expenses) or a knob they tune (the ideal portfolio's mapping).

use rusqlite::{params, Connection};

/// The `settings` schema: one row per key.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);",
    )
}

/// Monthly contribution, in the display currency. The FIRE plan's growth
/// engine; unset until the user states it.
pub const MONTHLY_DEPOSIT_EUR: &str = "fire_monthly_deposit_eur";
/// Retirement household expenses per month, in today's money.
pub const MONTHLY_EXPENSES_EUR: &str = "fire_monthly_expenses_eur";
/// Assumed annual inflation, percent.
pub const INFLATION_PCT: &str = "fire_inflation_pct";
/// Assumed annual portfolio return, percent.
pub const RETURN_PCT: &str = "fire_return_pct";

/// Ideal portfolio: the conviction score a name must clear to enter the goal.
pub const IDEAL_THRESHOLD: &str = "ideal_threshold";
/// Ideal portfolio: how steeply conviction becomes weight; 0 is equal-weight.
pub const IDEAL_STRENGTH: &str = "ideal_strength";
/// Ideal portfolio: maximum weight of a single name, percent.
pub const IDEAL_MAX_CAP_PCT: &str = "ideal_max_cap_pct";
/// Ideal portfolio: target share of the portfolio held as cash, percent.
/// Legacy: the hold is now a mode plus a value; this seeds them once.
pub const IDEAL_CASH_PCT: &str = "ideal_cash_pct";
/// Planner: buys smaller than this are not placed; IBKR's commission floor
/// makes micro-orders pure fee.
pub const PLANNER_MIN_TRADE: &str = "planner_min_trade_value";
/// The minimum trade value the planner starts with, euros.
pub const DEFAULT_MIN_TRADE: f64 = 300.0;

/// Ideal portfolio: how the cash hold is stated, "pct" or "eur".
pub const IDEAL_CASH_MODE: &str = "ideal_cash_mode";
/// Ideal portfolio: the cash hold itself, percent or euros per the mode.
pub const IDEAL_CASH_VALUE: &str = "ideal_cash_value";

/// One stored setting.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Setting {
    pub key: String,
    pub value: String,
}

/// Every stored setting. A plain read — no schema creation — so a read-only
/// connection against a database without the table degrades to "nothing set".
pub fn load_all(conn: &Connection) -> rusqlite::Result<Vec<Setting>> {
    let mut stmt = conn.prepare("SELECT key, value FROM settings ORDER BY key")?;
    let rows = stmt.query_map([], |row| {
        Ok(Setting {
            key: row.get(0)?,
            value: row.get(1)?,
        })
    })?;
    rows.collect()
}

/// One setting's value, or None when unset.
pub fn get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// Store one setting, replacing any prior value.
pub fn set(conn: &mut Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    ensure_schema(conn)?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_then_get_round_trips_and_replaces() {
        let path = std::env::temp_dir().join("fire-settings-round-trip.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        assert!(get(&conn, MONTHLY_DEPOSIT_EUR).is_none());
        set(&mut conn, MONTHLY_DEPOSIT_EUR, "500").unwrap();
        assert_eq!(get(&conn, MONTHLY_DEPOSIT_EUR).as_deref(), Some("500"));
        set(&mut conn, MONTHLY_DEPOSIT_EUR, "750").unwrap();
        assert_eq!(get(&conn, MONTHLY_DEPOSIT_EUR).as_deref(), Some("750"));
        let rows = load_all(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        std::fs::remove_file(path).ok();
    }
}
