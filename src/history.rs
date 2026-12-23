use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{
    Bar, BarSize, Broker, HistoryRequest, HistorySpan, IbkrBroker, PriceSeries, Security,
};
use crate::contrarian::{compute_contrarian_signal, ContrarianSignal};
use crate::scheduler::Job;
use crate::settings;

const CLIENT_ID: i32 = 133;

const TICK: Duration = Duration::from_secs(60);
const HISTORY_DAYS: i64 = 3_650;

pub const INTERVAL_MINUTES: &str = "history_interval_minutes";
const DEFAULT_INTERVAL_MINUTES: i64 = 360;

fn interval_secs(conn: &Connection) -> i64 {
    let minutes = settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| *m > 0)
        .unwrap_or(DEFAULT_INTERVAL_MINUTES);
    minutes * 60
}

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS price_history (
    conid  INTEGER NOT NULL,
    day    INTEGER NOT NULL,
    open   REAL    NOT NULL,
    high   REAL    NOT NULL,
    low    REAL    NOT NULL,
    close  REAL    NOT NULL,
    volume REAL,
    PRIMARY KEY (conid, day)
);",
    )?;
    crate::securities::ensure(conn)
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredSignal {
    pub conid: i32,
    pub score: f64,
    pub bundle: ContrarianSignal,
    pub computed_at: i64,
}

fn day_of(bar: &Bar) -> i64 {
    bar.time.unix_timestamp() / 86_400 * 86_400
}

pub fn upsert_bars(conn: &Connection, conid: i32, bars: &[Bar]) -> rusqlite::Result<usize> {
    let mut n = 0;
    for b in bars {
        conn.execute(
            "INSERT INTO price_history (conid, day, open, high, low, close, volume)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(conid, day) DO UPDATE SET
                open=excluded.open, high=excluded.high, low=excluded.low,
                close=excluded.close, volume=excluded.volume",
            params![conid, day_of(b), b.open, b.high, b.low, b.close, b.volume],
        )?;
        n += 1;
    }
    Ok(n)
}

pub fn store_signal(
    conn: &Connection,
    conid: i32,
    signal: &ContrarianSignal,
    computed_at: i64,
) -> rusqlite::Result<()> {
    let bundle = serde_json::to_string(signal)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.to_string().into()))?;
    conn.execute(
        "UPDATE securities SET
            contrarian_score = ?2,
            contrarian_bundle = ?3,
            contrarian_computed_at = ?4
         WHERE conid = ?1",
        params![conid, signal.opp_score, bundle, computed_at],
    )?;
    Ok(())
}

fn signal_from_row(row: &rusqlite::Row) -> rusqlite::Result<StoredSignal> {
    let bundle: String = row.get(2)?;
    let parsed = serde_json::from_str(&bundle).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            e.to_string().into(),
        )
    })?;
    Ok(StoredSignal {
        conid: row.get(0)?,
        score: row.get(1)?,
        bundle: parsed,
        computed_at: row.get(3)?,
    })
}

pub fn load_all_signals(conn: &Connection) -> rusqlite::Result<Vec<StoredSignal>> {
    let mut stmt = conn.prepare(
        "SELECT conid, contrarian_score, contrarian_bundle, contrarian_computed_at
         FROM securities
         WHERE contrarian_score IS NOT NULL
         ORDER BY conid",
    )?;
    let rows = stmt.query_map([], signal_from_row)?;
    rows.collect()
}

pub fn load_sparkline_series(
    conn: &Connection,
    limit: usize,
) -> rusqlite::Result<std::collections::HashMap<i32, Vec<f64>>> {
    let mut stmt = conn.prepare(
        "SELECT conid, close FROM (
             SELECT conid, close,
                    ROW_NUMBER() OVER (PARTITION BY conid ORDER BY day DESC) AS rn
             FROM price_history
         ) WHERE rn <= ?1 ORDER BY conid, rn DESC",
    )?;
    let rows = stmt.query_map(params![limit as i64], |row| {
        Ok((row.get::<_, i32>(0)?, row.get::<_, f64>(1)?))
    })?;
    let mut series: std::collections::HashMap<i32, Vec<f64>> = std::collections::HashMap::new();
    for r in rows {
        let (conid, close) = r?;
        series.entry(conid).or_default().push(close);
    }
    Ok(series)
}

fn last_synced(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT MAX(contrarian_computed_at) FROM securities",
        [],
        |row| row.get::<_, Option<i64>>(0),
    )
}

struct UniverseMember {
    conid: i32,
    security: Security,
    currency: String,
}

fn universe(conn: &Connection) -> rusqlite::Result<Vec<UniverseMember>> {
    let mut stmt = conn.prepare(
        "SELECT conid, symbol, exchange, venue_override, currency FROM securities ORDER BY symbol",
    )?;
    let rows = stmt.query_map([], |row| {
        let primary: String = row.get(2)?;
        let venue: String = row.get::<_, Option<String>>(3)?.unwrap_or(primary);
        Ok(UniverseMember {
            conid: row.get(0)?,
            security: Security {
                symbol: row.get(1)?,
                exchange: venue,
                conid: Some(row.get(0)?),
            },
            currency: row.get(4)?,
        })
    })?;
    rows.collect()
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sync_job(addr: String, db_path: String) -> Job {
    Job {
        name: "history_sync",
        interval: TICK,
        requires: vec![],
        timeout: None,
        body: Arc::new(move || {
            let addr = addr.clone();
            let db_path = db_path.clone();
            Box::pin(async move {
                let conn = Connection::open(&db_path)?;
                ensure_schema(&conn)?;
                let now = now_secs();
                let last = last_synced(&conn)?;
                let due = match last {
                    None => true,
                    Some(t) => now - t >= interval_secs(&conn),
                };
                if !due {
                    return Ok(());
                }

                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let members = universe(&conn)?;

                let mut done = 0;
                let mut skipped = 0;
                for m in &members {
                    let request = HistoryRequest {
                        security: m.security.clone(),
                        conid: m.conid,
                        currency: m.currency.clone(),
                        bar_size: BarSize::Day,
                        span: HistorySpan::Back(time::Duration::days(HISTORY_DAYS)),
                        series: PriceSeries::Trades,
                        regular_hours_only: true,
                    };
                    match broker.history(&request).await {
                        Ok(mut bars) => {
                            bars.sort_by_key(|b| b.time);
                            let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
                            let volumes: Vec<Option<f64>> = bars.iter().map(|b| b.volume).collect();
                            let signal = compute_contrarian_signal(&closes, &volumes);
                            upsert_bars(&conn, m.conid, &bars)?;
                            store_signal(&conn, m.conid, &signal, now)?;
                            done += 1;
                        }
                        Err(e) => {
                            eprintln!("history_sync: {} ({}): {e}", m.security.symbol, m.conid);
                            skipped += 1;
                        }
                    }
                }
                println!(
                    "history_sync: {done} securities synced, {skipped} skipped, into {db_path}"
                );
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contrarian::neutral_signal;

    fn fictional_bars() -> Vec<Bar> {
        (0..5)
            .map(|i| Bar {
                time: time::OffsetDateTime::from_unix_timestamp(1_700_000_000 + i * 86_400)
                    .unwrap(),
                open: 100.0 + i as f64,
                high: 101.0 + i as f64,
                low: 99.0 + i as f64,
                close: 100.5 + i as f64,
                volume: Some(1000.0 + i as f64),
                wap: None,
            })
            .collect()
    }

    #[test]
    fn bars_round_trip_and_closes_come_back_oldest_first() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        let bars = fictional_bars();
        assert_eq!(upsert_bars(&conn, 424242, &bars).unwrap(), 5);
        assert_eq!(upsert_bars(&conn, 424242, &bars).unwrap(), 5);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM price_history WHERE conid = ?1",
                params![424242],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 5);
        let last_close: f64 = conn
            .query_row(
                "SELECT close FROM price_history WHERE conid = ?1 ORDER BY day DESC LIMIT 1",
                params![424242],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(last_close, 104.5);
    }

    #[test]
    fn sparkline_series_is_limited_to_the_newest_days_oldest_first() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(upsert_bars(&conn, 424242, &fictional_bars()).unwrap(), 5);
        let other: Vec<Bar> = (0..3)
            .map(|i| Bar {
                time: time::OffsetDateTime::from_unix_timestamp(1_700_000_000 + i * 86_400)
                    .unwrap(),
                open: 50.0,
                high: 51.0,
                low: 49.0,
                close: 50.5 + i as f64,
                volume: None,
                wap: None,
            })
            .collect();
        assert_eq!(upsert_bars(&conn, 777, &other).unwrap(), 3);

        let series = load_sparkline_series(&conn, 90).unwrap();
        assert_eq!(series.len(), 2);
        assert_eq!(series[&424242], vec![100.5, 101.5, 102.5, 103.5, 104.5]);
        assert_eq!(series[&777], vec![50.5, 51.5, 52.5]);

        let limited = load_sparkline_series(&conn, 2).unwrap();
        assert_eq!(limited[&424242], vec![103.5, 104.5]);
        assert_eq!(limited[&777], vec![51.5, 52.5]);
    }

    #[test]
    fn signal_round_trips_with_its_bundle() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id)
             VALUES (424242, 'FAKE', 'TESTNOTREAL', 'Fictional', 'STK', 'Test', 'Test', '',
                'Common', 'TEST', 'EUR', 'Europe/Test')",
            [],
        )
        .unwrap();
        let signal = neutral_signal();
        store_signal(&conn, 424242, &signal, 1_700_000_000).unwrap();
        let all = load_all_signals(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].conid, 424242);
        assert_eq!(all[0].bundle, signal);
        assert_eq!(all[0].computed_at, 1_700_000_000);
    }
}
