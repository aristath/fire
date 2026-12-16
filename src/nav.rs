//! The `nav_history` table — one row per day: the account's net liquidation,
//! in the display currency, as the broker states it.
//!
//! IBKR's TWS API carries no historical account values, so the return series
//! is fire's own: a job upserts today's row, and the row for a day holds that
//! day's last reading. The return computed from it is money-weighted (the
//! investor's own return): the stated monthly deposit is the external flow,
//! solved for the rate whose compounded value equals today's NAV.

use rusqlite::{params, Connection};

use crate::broker::{Broker, IbkrBroker};
use crate::scheduler::Job;

/// The `nav_history` schema: one row per day.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS nav_history (
    day                 INTEGER PRIMARY KEY,
    net_liquidation_eur REAL    NOT NULL
);",
    )
}

/// One recorded day.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct NavPoint {
    /// Calendar day as YYYYMMDD.
    pub day: i64,
    pub net_liquidation_eur: f64,
}

/// Record today's reading, replacing any earlier reading of the same day: the
/// row for a day holds that day's last word.
pub fn upsert_day(conn: &Connection, day: i64, net_liquidation_eur: f64) -> rusqlite::Result<()> {
    ensure_schema(conn)?;
    conn.execute(
        "INSERT INTO nav_history (day, net_liquidation_eur) VALUES (?1, ?2)
         ON CONFLICT(day) DO UPDATE SET net_liquidation_eur = excluded.net_liquidation_eur",
        params![day, net_liquidation_eur],
    )?;
    Ok(())
}

/// Every recorded day, oldest first. A plain read — no schema creation — so a
/// read-only connection degrades to "nothing recorded".
pub fn load_series(conn: &Connection) -> rusqlite::Result<Vec<NavPoint>> {
    let mut stmt = conn.prepare("SELECT day, net_liquidation_eur FROM nav_history ORDER BY day")?;
    let rows = stmt.query_map([], |row| {
        Ok(NavPoint {
            day: row.get(0)?,
            net_liquidation_eur: row.get(1)?,
        })
    })?;
    rows.collect()
}

/// The money-weighted annual return of the recorded series, as a fraction per
/// year, or None when there is nothing to solve.
///
/// The investor's flows are the stated monthly deposit, placed on the first of
/// each month inside the recording window; the opening value is the first
/// recorded NAV. The rate solved for is the monthly rate whose compounded
/// opening value plus compounded deposits equals today's NAV; the annual
/// figure is that rate compounded twelve times.
pub fn money_weighted_annual_return(series: &[NavPoint], monthly_deposit_eur: f64) -> Option<f64> {
    if series.len() < 2 {
        return None;
    }
    let first = series.first()?;
    let last = series.last()?;
    let opening = first.net_liquidation_eur;
    let closing = last.net_liquidation_eur;
    // Calendar days between the endpoints: YYYYMMDD integers cannot be
    // differenced, so both ends become true day counts first.
    let days = (days_from_day(last.day) - days_from_day(first.day)) as f64;
    if opening <= 0.0 || closing < 0.0 || days < 29.0 {
        return None;
    }
    let months = days / 30.4375;

    // Future value of every flow at a candidate monthly rate: the opening
    // compounded over the window, each deposit compounded from its month to
    // the end. Deposits sit on the first of each month inside the window.
    let future_value = |rate: f64| -> f64 {
        let mut value = opening * (1.0 + rate).powf(months);
        let mut day = first.day;
        loop {
            day = next_month_first(day);
            if day >= last.day {
                break;
            }
            let months_from_end = (days_from_day(last.day) - days_from_day(day)) as f64 / 30.4375;
            value += monthly_deposit_eur * (1.0 + rate).powf(months_from_end);
        }
        value
    };

    // Bisect the monthly rate: more rate means more future value, so the
    // future value is monotone in the rate and the root is unique.
    let mut low = -0.09;
    let mut high = 0.25;
    if future_value(low) > closing {
        return None;
    }
    if future_value(high) < closing {
        return None;
    }
    for _ in 0..200 {
        let mid = (low + high) / 2.0;
        if future_value(mid) < closing {
            low = mid;
        } else {
            high = mid;
        }
    }
    let monthly = (low + high) / 2.0;
    Some((1.0 + monthly).powf(12.0) - 1.0)
}

/// True day count for a YYYYMMDD day: the inverse of [`day_from_unix`], by
/// Hinnant's civil-from-days algorithm run backwards.
pub fn days_from_day(day: i64) -> i64 {
    let y0 = day / 10000;
    let m = (day / 100) % 100;
    let d = day % 100;
    let y = if m <= 2 { y0 - 1 } else { y0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The first day of the month following a YYYYMMDD day.
fn next_month_first(day: i64) -> i64 {
    let year = day / 10000;
    let month = (day / 100) % 100;
    let (year, month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    year * 10000 + month * 100 + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(nav: &[(i64, f64)]) -> Vec<NavPoint> {
        nav.iter()
            .map(|&(day, value)| NavPoint {
                day,
                net_liquidation_eur: value,
            })
            .collect()
    }

    #[test]
    fn flat_nav_with_no_deposits_is_zero_return() {
        let s = series(&[(20260101, 10_000.0), (20260701, 10_000.0)]);
        let r = money_weighted_annual_return(&s, 0.0).unwrap();
        assert!(r.abs() < 1e-6, "{r}");
    }

    #[test]
    fn growing_nav_without_deposits_is_positive() {
        let s = series(&[(20260101, 10_000.0), (20270101, 11_000.0)]);
        let r = money_weighted_annual_return(&s, 0.0).unwrap();
        assert!((r - 0.10).abs() < 0.002, "{r}");
    }

    #[test]
    fn deposits_without_growth_dilute_the_return_negative() {
        // 10k opening, 500 a month for a year, ending at 10k: the investor
        // added money that did not grow, so the money-weighted rate is below
        // the time-weighted zero.
        let mut nav = vec![(20260101, 10_000.0)];
        let mut day = 20260101;
        for _ in 0..12 {
            day = next_month_first(day);
            nav.push((day, 10_000.0));
        }
        let r = money_weighted_annual_return(&series(&nav), 500.0).unwrap();
        assert!(r < 0.0, "{r}");
    }

    #[test]
    fn too_short_or_missing_series_is_none() {
        let s = series(&[(20260101, 10_000.0)]);
        assert!(money_weighted_annual_return(&s, 500.0).is_none());
        let s = series(&[(20260101, 10_000.0), (20260110, 10_000.0)]);
        assert!(money_weighted_annual_return(&s, 500.0).is_none());
    }

    #[test]
    fn upsert_replaces_the_same_day_and_keeps_order() {
        let path = std::env::temp_dir().join("fire-nav-upsert.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        upsert_day(&mut conn, 20260101, 100.0).unwrap();
        upsert_day(&mut conn, 20260102, 200.0).unwrap();
        upsert_day(&mut conn, 20260101, 150.0).unwrap();
        let rows = load_series(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].net_liquidation_eur, 150.0);
        std::fs::remove_file(path).ok();
    }
}
/// The client id the snapshot job connects with. 100 is the controller, 101
/// the app, 108/109 the data jobs, 110-119 the web UI, 120 the MCP reads.
const CLIENT_ID: i32 = 121;

/// How often the snapshot job looks; the row for a day holds that day's last
/// reading, so looking several times a day only refines today's value.
const INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// Calendar day as YYYYMMDD from unix seconds, by Hinnant's civil-from-days
/// algorithm — no date crate for one number.
pub fn day_from_unix(secs: i64) -> i64 {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    y * 10_000 + m * 100 + d
}

/// Today's net liquidation, one row per day: the return series is fire's own,
/// because IBKR's TWS API carries no historical account values. Like the
/// other data jobs, this opens its own broker connection per run and closes
/// it afterwards, so a gateway restart heals itself on the next tick.
pub fn sync_job(addr: String, db_path: String) -> Job {
    Job {
        name: "nav_snapshot",
        interval: INTERVAL,
        requires: vec![],
        timeout: None,
        body: std::sync::Arc::new(move || {
            let addr = addr.clone();
            let db_path = db_path.clone();
            Box::pin(async move {
                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let account = broker.account().await?;
                let value = if account.currency == "EUR" {
                    account.net_liquidation
                } else {
                    // A non-EUR base currency converts with the stored rates;
                    // without one the snapshot is skipped, not guessed.
                    let conn = Connection::open(&db_path)?;
                    let rates = crate::fx::load_rates(&conn)
                        .map_err(|e| format!("fx rates unavailable: {e}"))?;
                    match rates.get(&(account.currency.clone(), "EUR".to_string())) {
                        Some(rate) => account.net_liquidation * rate,
                        None => {
                            println!(
                                "nav_snapshot: no rate for {} -> EUR, skipping",
                                account.currency
                            );
                            return Ok(());
                        }
                    }
                };
                let day = day_from_unix(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0),
                );
                let mut conn = Connection::open(&db_path)?;
                upsert_day(&mut conn, day, value)?;
                println!("nav_snapshot: recorded {day} at {value:.2} EUR");
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod day_tests {
    use super::*;

    #[test]
    fn day_from_unix_matches_known_dates() {
        // Known epoch seconds: the epoch itself, 2024-03-01, and today's date
        // used across this codebase's documentation.
        assert_eq!(day_from_unix(0), 1970_01_01);
        assert_eq!(day_from_unix(1_709_251_200), 2024_03_01);
        assert_eq!(day_from_unix(1_709_164_800), 2024_02_29);
        assert_eq!(day_from_unix(1_797_379_200), 2026_12_16);
    }

    #[test]
    fn next_month_first_crosses_year_end() {
        assert_eq!(next_month_first(2026_12_15), 2027_01_01);
        assert_eq!(next_month_first(2026_01_31), 2026_02_01);
    }
}
