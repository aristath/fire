use rusqlite::{params, Connection};

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);",
    )
}

pub const MONTHLY_DEPOSIT_EUR: &str = "fire_monthly_deposit_eur";
pub const MONTHLY_EXPENSES_EUR: &str = "fire_monthly_expenses_eur";
pub const INFLATION_PCT: &str = "fire_inflation_pct";
pub const RETURN_PCT: &str = "fire_return_pct";

pub const IDEAL_THRESHOLD: &str = "ideal_threshold";
pub const IDEAL_STRENGTH: &str = "ideal_strength";
pub const IDEAL_MAX_CAP_PCT: &str = "ideal_max_cap_pct";
pub const IDEAL_CASH_PCT: &str = "ideal_cash_pct";
pub const PLANNER_MIN_TRADE: &str = "planner_min_trade_value";
pub const DEFAULT_MIN_TRADE: f64 = 400.0;

pub const IDEAL_CASH_MODE: &str = "ideal_cash_mode";
pub const IDEAL_CASH_VALUE: &str = "ideal_cash_value";

pub const TRADING_MODE: &str = "trading_mode";

pub const UI_THEME: &str = "ui_theme";
pub const UI_THEMES: [&str; 3] = ["system", "latte", "mocha"];

pub const UI_REFRESH_SECONDS: &str = "ui_refresh_seconds";
pub const DEFAULT_UI_REFRESH_SECONDS: u64 = 30;
pub const MAX_UI_REFRESH_SECONDS: u64 = 86_400;

pub fn get_trading_mode(conn: &Connection) -> crate::broker::TradingMode {
    get(conn, TRADING_MODE)
        .map(|v| crate::broker::TradingMode::parse(&v))
        .unwrap_or_default()
}

pub fn set_trading_mode(
    conn: &mut Connection,
    mode: crate::broker::TradingMode,
) -> rusqlite::Result<()> {
    set(conn, TRADING_MODE, mode.as_str())
}

pub fn get_ui_theme(conn: &Connection) -> &'static str {
    match get(conn, UI_THEME).as_deref() {
        Some("latte") => "latte",
        Some("mocha") => "mocha",
        _ => "system",
    }
}

pub fn set_ui_theme(conn: &Connection, theme: &str) -> rusqlite::Result<()> {
    set(conn, UI_THEME, theme)
}

pub fn get_ui_refresh_seconds(conn: &Connection) -> u64 {
    get(conn, UI_REFRESH_SECONDS)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&s| s <= MAX_UI_REFRESH_SECONDS)
        .unwrap_or(DEFAULT_UI_REFRESH_SECONDS)
}

pub fn set_ui_refresh_seconds(conn: &Connection, seconds: u64) -> rusqlite::Result<()> {
    set(conn, UI_REFRESH_SECONDS, &seconds.to_string())
}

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

    #[test]
    fn trading_mode_defaults_to_research_and_fails_safe() {
        use crate::broker::TradingMode;
        let mut conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
        set_trading_mode(&mut conn, TradingMode::Live).unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Live);
        set_trading_mode(&mut conn, TradingMode::Research).unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
        set(&conn, TRADING_MODE, "banana").unwrap();
        assert_eq!(get_trading_mode(&conn), TradingMode::Research);
    }

    #[test]
    fn ui_prefs_default_round_trip_and_fail_safe() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(get_ui_theme(&conn), "system");
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
        set_ui_theme(&conn, "mocha").unwrap();
        set_ui_refresh_seconds(&conn, 0).unwrap();
        assert_eq!(get_ui_theme(&conn), "mocha");
        assert_eq!(get_ui_refresh_seconds(&conn), 0);
        set(&conn, UI_THEME, "banana").unwrap();
        set(&conn, UI_REFRESH_SECONDS, "soon").unwrap();
        assert_eq!(get_ui_theme(&conn), "system");
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
        set(&conn, UI_REFRESH_SECONDS, "999999999").unwrap();
        assert_eq!(get_ui_refresh_seconds(&conn), DEFAULT_UI_REFRESH_SECONDS);
    }
}
