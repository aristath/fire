//! Price history and the contrarian signal computed from it.
//!
//! The `prices` table holds *now*; this module holds *then*. Two tables:
//!
//! - `price_history` — daily OHLCV bars per security, fed by the broker's
//!   own historical-data API (the completed [`crate::broker::Broker`] seam),
//!   one row per (conid, day), upserted. This is the raw material for the
//!   deterministic strategy and any future backtester.
//! - `contrarian_signals` — the current [`ContrarianSignal`] per security,
//!   recomputed from the stored closes whenever history syncs: the score plus
//!   the full bundle behind it, stamped with when fire computed it.
//!
//! The sync job walks the universe, pulls a year of daily bars per security
//! through the broker (the adapter's pacer owns the vendor's request pacing),
//! stores the bars, and recomputes the signal. One bad security never fails
//! the run — it is logged and skipped, and the next tick retries it.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{
    Bar, BarSize, Broker, HistoryRequest, HistorySpan, IbkrBroker, PriceSeries, Security,
};
use crate::contrarian::{compute_contrarian_signal, ContrarianSignal};
use crate::scheduler::Job;
use crate::settings;

/// This job's API client id — unique per connection, per the gateway.
const CLIENT_ID: i32 = 133;

/// The job wakes every minute and syncs when the configured interval passed.
const TICK: Duration = Duration::from_secs(60);
/// How far back each history pull reaches: a year of daily bars covers the
/// 252-day drawdown window with margin.
const HISTORY_DAYS: i64 = 365;

/// The market the dip term is measured against: Vanguard's whole-world equity
/// ETF, routed over SMART (US history permissions cover it; the European
/// venues this account cannot read).
const BENCHMARK_SYMBOL: &str = "VT";
const BENCHMARK_EXCHANGE: &str = "SMART";

pub const INTERVAL_MINUTES: &str = "history_interval_minutes";
const DEFAULT_INTERVAL_MINUTES: i64 = 360;

fn interval_secs(conn: &Connection) -> i64 {
    let minutes = settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| *m > 0)
        .unwrap_or(DEFAULT_INTERVAL_MINUTES);
    minutes * 60
}

/// The `price_history`, `benchmark_history`, and `contrarian_signals` schemas.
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
);
CREATE TABLE IF NOT EXISTS benchmark_history (
    day   INTEGER PRIMARY KEY,
    close REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS contrarian_signals (
    conid       INTEGER PRIMARY KEY,
    score       REAL    NOT NULL,
    bundle      TEXT    NOT NULL,
    computed_at INTEGER NOT NULL
);",
    )
}

/// One stored contrarian signal: the score, the full bundle, its moment.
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

/// Upsert one security's bars; returns how many rows were written.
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

/// Upsert the benchmark's daily closes — the market's own series, kept for
/// audit and charts, keyed by day alone (there is exactly one benchmark).
pub fn upsert_benchmark(conn: &Connection, bars: &[Bar]) -> rusqlite::Result<usize> {
    let mut n = 0;
    for b in bars {
        conn.execute(
            "INSERT INTO benchmark_history (day, close) VALUES (?1, ?2)
             ON CONFLICT(day) DO UPDATE SET close = excluded.close",
            params![day_of(b), b.close],
        )?;
        n += 1;
    }
    Ok(n)
}

/// Store one computed signal (upsert); the bundle rides along as JSON so the
/// score is always auditable against the numbers behind it.
pub fn store_signal(
    conn: &Connection,
    conid: i32,
    signal: &ContrarianSignal,
    computed_at: i64,
) -> rusqlite::Result<()> {
    let bundle = serde_json::to_string(signal).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.to_string().into()))?;
    conn.execute(
        "INSERT INTO contrarian_signals (conid, score, bundle, computed_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(conid) DO UPDATE SET
            score=excluded.score, bundle=excluded.bundle, computed_at=excluded.computed_at",
        params![conid, signal.opp_score, bundle, computed_at],
    )?;
    Ok(())
}

fn signal_from_row(row: &rusqlite::Row) -> rusqlite::Result<StoredSignal> {
    let bundle: String = row.get(2)?;
    let parsed = serde_json::from_str(&bundle).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.to_string().into())
    })?;
    Ok(StoredSignal {
        conid: row.get(0)?,
        score: row.get(1)?,
        bundle: parsed,
        computed_at: row.get(3)?,
    })
}

/// Every stored signal. A plain read — no schema creation.
pub fn load_all_signals(conn: &Connection) -> rusqlite::Result<Vec<StoredSignal>> {
    let mut stmt = conn.prepare(
        "SELECT conid, score, bundle, computed_at FROM contrarian_signals ORDER BY conid",
    )?;
    let rows = stmt.query_map([], signal_from_row)?;
    rows.collect()
}

/// The newest computed_at across all signals — the sync's last-run stamp.
/// `MAX` over an empty table is one NULL row, so the row itself is always
/// there and only the value is optional.
fn last_synced(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT MAX(computed_at) FROM contrarian_signals",
        [],
        |row| row.get::<_, Option<i64>>(0),
    )
}

/// One universe member the sync knows how to fetch history for.
struct UniverseMember {
    conid: i32,
    security: Security,
}

fn universe(conn: &Connection) -> rusqlite::Result<Vec<UniverseMember>> {
    // The effective venue: the user's override when set, else the primary.
    let mut stmt = conn.prepare(
        "SELECT conid, symbol, exchange, venue_override FROM securities ORDER BY symbol",
    )?;
    let rows = stmt.query_map([], |row| {
        let primary: String = row.get(2)?;
        let venue: String = row
            .get::<_, Option<String>>(3)?
            .unwrap_or(primary);
        Ok(UniverseMember {
            conid: row.get(0)?,
            security: Security {
                symbol: row.get(1)?,
                exchange: venue,
            },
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

/// The heartbeat job: when due, connect to the broker, pull a year of daily
/// bars for every universe security, store the bars, and recompute the
/// contrarian signal from the stored closes.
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

                // A fresh connection each run: self-healing after a gateway
                // restart, no state shared with other jobs.
                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let members = universe(&conn)?;

                // The market benchmark: the dip term measures each name's
                // drawdown against the market's own. VT is the whole-world
                // equity ETF, fetched over SMART like any US listing; its
                // closes are USD, so the comparison is approximate for
                // non-USD names — good enough to tell a systemic fall from a
                // name's own repricing. A failed fetch degrades to Sentinel's
                // benchmark-free behavior, never blocks the run.
                let benchmark_request = HistoryRequest {
                    security: Security {
                        symbol: BENCHMARK_SYMBOL.to_string(),
                        exchange: BENCHMARK_EXCHANGE.to_string(),
                    },
                    bar_size: BarSize::Day,
                    span: HistorySpan::Back(time::Duration::days(HISTORY_DAYS)),
                    series: PriceSeries::Trades,
                    regular_hours_only: true,
                };
                let benchmark_dd252 = match broker.history(&benchmark_request).await {
                    Ok(mut bars) => {
                        bars.sort_by_key(|b| b.time);
                        upsert_benchmark(&conn, &bars)?;
                        let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
                        let dd = crate::contrarian::dd252_from_closes(&closes);
                        println!("history_sync: benchmark {BENCHMARK_SYMBOL} dd252 {dd:.4}");
                        Some(dd)
                    }
                    Err(e) => {
                        eprintln!("history_sync: benchmark {BENCHMARK_SYMBOL}: {e}");
                        None
                    }
                };

                let mut done = 0;
                let mut skipped = 0;
                for m in &members {
                    let request = HistoryRequest {
                        security: m.security.clone(),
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
                            let signal =
                                compute_contrarian_signal(&closes, &volumes, benchmark_dd252);
                            upsert_bars(&conn, m.conid, &bars)?;
                            store_signal(&conn, m.conid, &signal, now)?;
                            done += 1;
                        }
                        Err(e) => {
                            // One bad security must not sink the run.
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
        // an upsert of the same days updates, not duplicates
        assert_eq!(upsert_bars(&conn, 424242, &bars).unwrap(), 5);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM price_history WHERE conid = ?1", params![424242], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 5);
        let last_close: f64 = conn
            .query_row("SELECT close FROM price_history WHERE conid = ?1 ORDER BY day DESC LIMIT 1", params![424242], |r| r.get(0))
            .unwrap();
        assert_eq!(last_close, 104.5);
    }

    #[test]
    fn signal_round_trips_with_its_bundle() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        let signal = neutral_signal();
        store_signal(&conn, 424242, &signal, 1_700_000_000).unwrap();
        let all = load_all_signals(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].conid, 424242);
        assert_eq!(all[0].bundle, signal);
        assert_eq!(all[0].computed_at, 1_700_000_000);
    }
}
