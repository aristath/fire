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
pub const DEFAULT_MIN_TRADE: f64 = 400.0;

/// Ideal portfolio: how the cash hold is stated, "pct" or "eur".
pub const IDEAL_CASH_MODE: &str = "ideal_cash_mode";
/// Ideal portfolio: the cash hold itself, percent or euros per the mode.
pub const IDEAL_CASH_VALUE: &str = "ideal_cash_value";

/// The trading switch: `"research"` (default) or `"live"`. Research refuses
/// every order at the broker seam; only an explicit `live` allows trades.
pub const TRADING_MODE: &str = "trading_mode";

/// UI: the color theme — `"system"` (default), `"latte"` or `"mocha"`.
/// `"system"` follows the OS preference, resolved client-side so the page
/// never paints in the wrong theme before Alpine loads.
pub const UI_THEME: &str = "ui_theme";
/// The theme values the write door accepts; anything else reads as "system".
pub const UI_THEMES: [&str; 3] = ["system", "latte", "mocha"];

/// UI: how often the page polls the API, in seconds; 0 disables polling.
pub const UI_REFRESH_SECONDS: &str = "ui_refresh_seconds";
/// The poll interval the UI starts with when nothing is stored: often enough
/// to feel live, slow enough to leave the per-request broker connections
/// alone.
pub const DEFAULT_UI_REFRESH_SECONDS: u64 = 30;
/// The largest poll interval accepted; a day is plenty for a background tab.
pub const MAX_UI_REFRESH_SECONDS: u64 = 86_400;

/// The stored mode, parsed fail-safe: missing or unknown values are research.
pub fn get_trading_mode(conn: &Connection) -> crate::broker::TradingMode {
    get(conn, TRADING_MODE)
        .map(|v| crate::broker::TradingMode::parse(&v))
        .unwrap_or_default()
}

/// Store the trading switch. Callers validate the value is a real mode first;
/// anything else must be refused at the write door, not coerced here.
pub fn set_trading_mode(
    conn: &mut Connection,
    mode: crate::broker::TradingMode,
) -> rusqlite::Result<()> {
    set(conn, TRADING_MODE, mode.as_str())
}

/// The stored UI theme, parsed fail-safe: missing or unknown values are
/// "system", never a half-valid theme string reaching the page.
pub fn get_ui_theme(conn: &Connection) -> &'static str {
    match get(conn, UI_THEME).as_deref() {
        Some("latte") => "latte",
        Some("mocha") => "mocha",
        _ => "system",
    }
}

/// Store the UI theme. Callers validate against [`UI_THEMES`] first.
pub fn set_ui_theme(conn: &Connection, theme: &str) -> rusqlite::Result<()> {
    set(conn, UI_THEME, theme)
}

/// The stored poll interval in seconds, parsed fail-safe: missing, unparsable
/// or absurd values fall back to the default, and 0 (off) stays 0.
pub fn get_ui_refresh_seconds(conn: &Connection) -> u64 {
    get(conn, UI_REFRESH_SECONDS)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s <= MAX_UI_REFRESH_SECONDS)
        .unwrap_or(DEFAULT_UI_REFRESH_SECONDS)
}

/// Store the poll interval. Callers validate the range first.
pub fn set_ui_refresh_seconds(conn: &Connection, seconds: u64) -> rusqlite::Result<()> {
    set(conn, UI_REFRESH_SECONDS, &seconds.to_string())
}

/// One setting's value, or None when unset.
/// The checked read: a failed query is an error, not an unset key. Callers
/// that must not mistake a busy lock for "never stored" use this.
pub fn get_checked(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    ensure_schema(conn)?;
    let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
    let mut rows = stmt.query_map(rusqlite::params![key], |row| row.get::<_, String>(0))?;
    match rows.next() {
        Some(v) => Ok(Some(v?)),
        None => Ok(None),
    }
}

pub fn get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

/// Store one setting, replacing any prior value.
pub fn set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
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
        let conn = Connection::open(&path).unwrap();
        assert!(get(&conn, MONTHLY_DEPOSIT_EUR).is_none());
        set(&conn, MONTHLY_DEPOSIT_EUR, "500").unwrap();
        assert_eq!(get(&conn, MONTHLY_DEPOSIT_EUR).as_deref(), Some("500"));
        set(&conn, MONTHLY_DEPOSIT_EUR, "750").unwrap();
        assert_eq!(get(&conn, MONTHLY_DEPOSIT_EUR).as_deref(), Some("750"));
        std::fs::remove_file(path).ok();
    }

    /// The trading switch defaults to research, round-trips, and parses
    /// fail-safe: anything unknown is research, never live.
    #[test]
    fn trading_mode_defaults_to_research_and_fails_safe() {
        use crate::broker::TradingMode;
        let mut conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        // unset -> research
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
        // round trip
        set_trading_mode(&mut conn, TradingMode::Live).unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Live);
        set_trading_mode(&mut conn, TradingMode::Research).unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
        // garbage in the table still reads as research
        set(&conn, TRADING_MODE, "banana").unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
    }

    /// UI prefs: defaults are system theme + the default poll interval, both
    /// parse fail-safe, and both round-trip through the table.
    #[test]
    fn ui_prefs_default_round_trip_and_fail_safe() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        // unset -> system / default interval
        assert_eq!(get_ui_theme(&conn), "system");
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
        // round trip
        set_ui_theme(&conn, "mocha").unwrap();
        set_ui_refresh_seconds(&conn, 0).unwrap();
        assert_eq!(get_ui_theme(&conn), "mocha");
        assert_eq!(get_ui_refresh_seconds(&conn), 0); // 0 (off) is kept, not defaulted
                                                      // garbage reads as the safe defaults
        set(&conn, UI_THEME, "banana").unwrap();
        set(&conn, UI_REFRESH_SECONDS, "soon").unwrap();
        assert_eq!(get_ui_theme(&conn), "system");
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
        // an absurd interval is clamped to the default by the read
        set(&conn, UI_REFRESH_SECONDS, "999999999").unwrap();
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
    }
}
