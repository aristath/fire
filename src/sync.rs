//! The broker picture, copied into fire's database.
//!
//! The app never asks the broker for anything at display time. A job pings
//! IBKR on a configurable heartbeat, stores positions and the account summary
//! here, and every read path in the app reads this database. When the broker
//! is down, in its maintenance window, or occupied by another login, the app
//! keeps showing the last stored picture instead of spinning or failing.
//!
//! Two tables: `positions` (one row per held security, the last synced
//! picture of it) and `account_snapshot` (one row, the account totals). Both
//! carry `synced_at` so readers can say how old the picture is.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::broker::{Broker, IbkrBroker};
use crate::scheduler::Job;
use crate::settings;

/// The client id the sync job connects with; the web UI no longer connects at
/// all, so the slots are free for this.
pub const CLIENT_ID: i32 = 122;

/// How often the job looks when the setting is untouched.
pub const DEFAULT_INTERVAL_MINUTES: i64 = 5;

/// The ticker cadence: the job wakes this often and skips the sync unless the
/// configured interval has passed, so changing the interval needs no restart.
const TICK: Duration = Duration::from_secs(60);

/// The minutes between syncs, as a setting.
pub const INTERVAL_MINUTES: &str = "sync_interval_minutes";

/// The schemas: one row per held security, and one row for the account.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS positions (
    conid           INTEGER PRIMARY KEY,
    quantity        REAL    NOT NULL,
    average_cost    REAL    NOT NULL,
    market_price    REAL    NOT NULL,
    currency        TEXT    NOT NULL,
    market_value    REAL    NOT NULL,
    unrealized_pnl  REAL    NOT NULL,
    realized_pnl    REAL    NOT NULL,
    synced_at       INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS account_snapshot (
    id               INTEGER PRIMARY KEY CHECK (id = 1),
    net_liquidation  REAL    NOT NULL,
    cash             REAL    NOT NULL,
    currency         TEXT    NOT NULL,
    synced_at        INTEGER NOT NULL
);",
    )
}

/// One held security as last synced.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct StoredPosition {
    pub conid: i32,
    pub quantity: f64,
    pub average_cost: f64,
    pub market_price: f64,
    /// The currency the amounts are stated in (the listing currency).
    pub currency: String,
    pub market_value: f64,
    pub unrealized_pnl: f64,
    pub realized_pnl: f64,
    pub synced_at: i64,
}

/// The account totals as last synced, in the account's base currency.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct StoredAccount {
    pub net_liquidation: f64,
    pub cash: f64,
    pub currency: String,
    pub synced_at: i64,
}

/// Store one position, replacing the previous picture of it.
pub fn upsert_position(conn: &Connection, pos: &StoredPosition) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO positions (conid, quantity, average_cost, market_price, currency,
                                market_value, unrealized_pnl, realized_pnl, synced_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(conid) DO UPDATE SET
            quantity       = excluded.quantity,
            average_cost   = excluded.average_cost,
            market_price   = excluded.market_price,
            currency       = excluded.currency,
            market_value   = excluded.market_value,
            unrealized_pnl = excluded.unrealized_pnl,
            realized_pnl   = excluded.realized_pnl,
            synced_at      = excluded.synced_at",
        params![
            pos.conid,
            pos.quantity,
            pos.average_cost,
            pos.market_price,
            pos.currency,
            pos.market_value,
            pos.unrealized_pnl,
            pos.realized_pnl,
            pos.synced_at,
        ],
    )?;
    Ok(())
}

/// Store the account totals; the single row is replaced whole.
pub fn upsert_account(conn: &Connection, account: &StoredAccount) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO account_snapshot (id, net_liquidation, cash, currency, synced_at)
         VALUES (1, ?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
            net_liquidation = excluded.net_liquidation,
            cash            = excluded.cash,
            currency        = excluded.currency,
            synced_at       = excluded.synced_at",
        params![
            account.net_liquidation,
            account.cash,
            account.currency,
            account.synced_at,
        ],
    )?;
    Ok(())
}

/// Every stored position. A plain read — no schema creation — so a read-only
/// connection against a database without the tables degrades to "nothing".
pub fn load_positions(conn: &Connection) -> rusqlite::Result<Vec<StoredPosition>> {
    let mut stmt = conn.prepare(
        "SELECT conid, quantity, average_cost, market_price, currency, market_value,
                unrealized_pnl, realized_pnl, synced_at
         FROM positions ORDER BY conid",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredPosition {
            conid: row.get(0)?,
            quantity: row.get(1)?,
            average_cost: row.get(2)?,
            market_price: row.get(3)?,
            currency: row.get(4)?,
            market_value: row.get(5)?,
            unrealized_pnl: row.get(6)?,
            realized_pnl: row.get(7)?,
            synced_at: row.get(8)?,
        })
    })?;
    rows.collect()
}

/// The stored account totals, or None when nothing has been synced yet.
pub fn load_account(conn: &Connection) -> rusqlite::Result<Option<StoredAccount>> {
    conn.query_row(
        "SELECT net_liquidation, cash, currency, synced_at FROM account_snapshot WHERE id = 1",
        [],
        |row| {
            Ok(StoredAccount {
                net_liquidation: row.get(0)?,
                cash: row.get(1)?,
                currency: row.get(2)?,
                synced_at: row.get(3)?,
            })
        },
    )
    .optional_or_none()
}

/// Whether a sync is due: never synced, or the last one is older than the
/// interval.
pub fn due(synced_at: Option<i64>, now: i64, interval_secs: i64) -> bool {
    match synced_at {
        None => true,
        Some(t) => now - t >= interval_secs,
    }
}

/// The configured heartbeat in seconds.
pub fn interval_secs(conn: &Connection) -> i64 {
    let minutes = settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| *m > 0)
        .unwrap_or(DEFAULT_INTERVAL_MINUTES);
    minutes * 60
}

/// The heartbeat job: wake every minute, sync when the configured interval
/// has passed. One broker connection per sync, closed afterwards, so a gateway
/// restart heals itself on the next tick and nothing else depends on it.
pub fn sync_job(addr: String, db_path: String) -> Job {
    Job {
        name: "broker_sync",
        interval: TICK,
        requires: vec![],
        timeout: None,
        body: Arc::new(move || {
            let addr = addr.clone();
            let db_path = db_path.clone();
            Box::pin(async move {
                let mut conn = Connection::open(&db_path)?;
                ensure_schema(&conn)?;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let last = load_account(&conn)?.map(|a| a.synced_at);
                if !due(last, now, interval_secs(&conn)) {
                    return Ok(());
                }

                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let account = broker.account().await?;
                let holdings = broker.holdings().await?;

                // The position feed names securities by symbol and exchange;
                // the reference table is where the conid and the listing
                // currency live.
                let by_name: HashMap<(String, String), (i32, String)> = securities_names(&conn)?;
                let mut stored = Vec::with_capacity(holdings.len());
                let mut skipped = 0;
                for h in &holdings {
                    match by_name.get(&(h.security.symbol.clone(), h.security.exchange.clone())) {
                        Some((conid, currency)) => stored.push(StoredPosition {
                            conid: *conid,
                            quantity: h.quantity,
                            average_cost: h.average_cost,
                            market_price: h.market_price,
                            currency: currency.clone(),
                            market_value: h.market_value,
                            unrealized_pnl: h.unrealized_pnl,
                            realized_pnl: h.realized_pnl,
                            synced_at: now,
                        }),
                        None => skipped += 1,
                    }
                }

                let tx = conn.transaction()?;
                for pos in &stored {
                    upsert_position(&tx, pos)?;
                }
                upsert_account(
                    &tx,
                    &StoredAccount {
                        net_liquidation: account.net_liquidation,
                        cash: account.cash,
                        currency: account.currency.clone(),
                        synced_at: now,
                    },
                )?;
                // The return series rides along: today's row takes today's
                // last reading, so the daily nav needs no job of its own.
                let rates = crate::fx::load_rates(&tx).unwrap_or_default();
                let value = if account.currency == "EUR" {
                    Some(account.net_liquidation)
                } else {
                    rates
                        .get(&(account.currency.clone(), "EUR".to_string()))
                        .copied()
                        .map(|rate| account.net_liquidation * rate)
                };
                if let Some(value) = value {
                    let day = crate::nav::day_from_unix(now);
                    crate::nav::upsert_day(&tx, day, value)?;
                }
                tx.commit()?;
                println!(
                    "broker_sync: stored {} positions + account at {now} (skipped {skipped} unknown)",
                    stored.len()
                );
                Ok(())
            })
        }),
    }
}

/// (symbol, exchange) -> (conid, listing currency), from the reference table.
fn securities_names(
    conn: &Connection,
) -> rusqlite::Result<HashMap<(String, String), (i32, String)>> {
    Ok(crate::securities::load_all(conn)?
        .into_iter()
        .map(|d| ((d.symbol, d.exchange), (d.conid, d.currency)))
        .collect())
}

trait OptionalOrNone<T> {
    fn optional_or_none(self) -> rusqlite::Result<Option<T>>;
}

impl<T> OptionalOrNone<T> for rusqlite::Result<T> {
    fn optional_or_none(self) -> rusqlite::Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(conid: i32, synced_at: i64) -> StoredPosition {
        StoredPosition {
            conid,
            quantity: 10.0,
            average_cost: 100.0,
            market_price: 110.0,
            currency: "EUR".to_string(),
            market_value: 1100.0,
            unrealized_pnl: 100.0,
            realized_pnl: 0.0,
            synced_at,
        }
    }

    #[test]
    fn due_when_never_synced_and_when_older_than_interval() {
        assert!(due(None, 1000, 300));
        assert!(!due(Some(800), 1000, 300));
        assert!(due(Some(700), 1000, 300));
        assert!(!due(Some(1000), 1000, 300));
    }

    #[test]
    fn positions_round_trip_and_replace() {
        let path = std::env::temp_dir().join("fire-sync-positions.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        ensure_schema(&conn).unwrap();
        upsert_position(&mut conn, &pos(1, 100)).unwrap();
        upsert_position(&mut conn, &pos(2, 100)).unwrap();
        let mut changed = pos(1, 200);
        changed.market_price = 90.0;
        upsert_position(&mut conn, &changed).unwrap();
        let rows = load_positions(&conn).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].market_price, 90.0);
        assert_eq!(rows[0].synced_at, 200);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn account_round_trips_as_one_row() {
        let path = std::env::temp_dir().join("fire-sync-account.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        ensure_schema(&conn).unwrap();
        assert!(load_account(&conn).unwrap().is_none());
        upsert_account(
            &mut conn,
            &StoredAccount {
                net_liquidation: 20000.0,
                cash: 500.0,
                currency: "EUR".to_string(),
                synced_at: 100,
            },
        )
        .unwrap();
        upsert_account(
            &mut conn,
            &StoredAccount {
                net_liquidation: 21000.0,
                cash: 600.0,
                currency: "EUR".to_string(),
                synced_at: 200,
            },
        )
        .unwrap();
        let account = load_account(&conn).unwrap().unwrap();
        assert_eq!(account.net_liquidation, 21000.0);
        assert_eq!(account.synced_at, 200);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn interval_comes_from_settings_with_a_floor_of_one() {
        let path = std::env::temp_dir().join("fire-sync-interval.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        settings::ensure_schema(&conn).unwrap();
        assert_eq!(interval_secs(&conn), DEFAULT_INTERVAL_MINUTES * 60);
        settings::set(&mut conn, INTERVAL_MINUTES, "0").unwrap();
        assert_eq!(interval_secs(&conn), DEFAULT_INTERVAL_MINUTES * 60);
        settings::set(&mut conn, INTERVAL_MINUTES, "15").unwrap();
        assert_eq!(interval_secs(&conn), 900);
        std::fs::remove_file(path).ok();
    }
}
