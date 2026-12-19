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
    )?;
    // Later additions: the richer account tags, nullable so an old row stays
    // readable until the next sync fills them in.
    for (col, ty) in [
        ("buying_power", "REAL"),
        ("settled_cash", "REAL"),
        ("accrued_cash", "REAL"),
        ("gross_position_value", "REAL"),
        ("equity_with_loan", "REAL"),
        ("available_funds", "REAL"),
        ("excess_liquidity", "REAL"),
        ("settled_cash_by_date", "TEXT"),
        ("daily_pnl", "REAL"),
        ("broker_unrealized_pnl", "REAL"),
        ("broker_realized_pnl", "REAL"),
    ] {
        let has: bool = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('account_snapshot') WHERE name = ?1",
            [col],
            |r| r.get(0),
        )?;
        if !has {
            conn.execute(
                &format!("ALTER TABLE account_snapshot ADD COLUMN {col} {ty}"),
                [],
            )?;
        }
    }
    Ok(())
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

/// The account totals as last synced, in the account's base currency. The
/// optional tags are null until the broker has reported them (and stay null
/// when the gateway does not send a tag at all).
#[derive(Debug, Clone, Default, serde::Serialize, PartialEq)]
pub struct StoredAccount {
    pub net_liquidation: f64,
    pub cash: f64,
    pub currency: String,
    pub synced_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buying_power: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_cash: Option<f64>,
    /// Raw `SettledCashByDate` ledger row ("20261218:507.41;20261222:106.19"),
    /// base currency — when cash from recent trades settles (T+2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_cash_by_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accrued_cash: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gross_position_value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equity_with_loan: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_funds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excess_liquidity: Option<f64>,
    /// Broker-reported P&L (reqPnL), as of the same sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_unrealized_pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_realized_pnl: Option<f64>,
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
        "INSERT INTO account_snapshot (id, net_liquidation, cash, currency, synced_at,
                                       buying_power, settled_cash, settled_cash_by_date,
                                       accrued_cash,
                                       gross_position_value, equity_with_loan,
                                       available_funds, excess_liquidity,
                                       daily_pnl, broker_unrealized_pnl, broker_realized_pnl)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(id) DO UPDATE SET
            net_liquidation       = excluded.net_liquidation,
            cash                 = excluded.cash,
            currency             = excluded.currency,
            synced_at            = excluded.synced_at,
            buying_power         = excluded.buying_power,
            settled_cash         = excluded.settled_cash,
            settled_cash_by_date = excluded.settled_cash_by_date,
            accrued_cash         = excluded.accrued_cash,
            gross_position_value = excluded.gross_position_value,
            equity_with_loan     = excluded.equity_with_loan,
            available_funds      = excluded.available_funds,
            excess_liquidity     = excluded.excess_liquidity,
            daily_pnl            = excluded.daily_pnl,
            broker_unrealized_pnl = excluded.broker_unrealized_pnl,
            broker_realized_pnl  = excluded.broker_realized_pnl",
        params![
            account.net_liquidation,
            account.cash,
            account.currency,
            account.synced_at,
            account.buying_power,
            account.settled_cash,
            account.settled_cash_by_date,
            account.accrued_cash,
            account.gross_position_value,
            account.equity_with_loan,
            account.available_funds,
            account.excess_liquidity,
            account.daily_pnl,
            account.broker_unrealized_pnl,
            account.broker_realized_pnl,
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
        "SELECT net_liquidation, cash, currency, synced_at, buying_power, settled_cash,
                settled_cash_by_date, accrued_cash, gross_position_value, equity_with_loan,
                available_funds, excess_liquidity, daily_pnl, broker_unrealized_pnl,
                broker_realized_pnl
         FROM account_snapshot WHERE id = 1",
        [],
        |row| {
            Ok(StoredAccount {
                net_liquidation: row.get(0)?,
                cash: row.get(1)?,
                currency: row.get(2)?,
                synced_at: row.get(3)?,
                buying_power: row.get(4)?,
                settled_cash: row.get(5)?,
                settled_cash_by_date: row.get(6)?,
                accrued_cash: row.get(7)?,
                gross_position_value: row.get(8)?,
                equity_with_loan: row.get(9)?,
                available_funds: row.get(10)?,
                excess_liquidity: row.get(11)?,
                daily_pnl: row.get(12)?,
                broker_unrealized_pnl: row.get(13)?,
                broker_realized_pnl: row.get(14)?,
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
                // The broker-side P&L rides along; a gateway that refuses
                // reqPnL must not fail the whole sync.
                let pnl = broker.account_pnl().await.ok();
                // Same for the streaming ledger: SettledCashByDate carries the
                // T+2 settlement schedule plain SettledCash does not.
                let settled_by_date = broker.account_values().await.ok().and_then(|rows| {
                    rows.iter()
                        .find(|r| r.tag == "SettledCashByDate" && r.currency == "BASE")
                        .or_else(|| rows.iter().find(|r| r.tag == "SettledCashByDate"))
                        .map(|r| r.value.clone())
                });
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
                        buying_power: Some(account.buying_power),
                        settled_cash: account.settled_cash,
                        settled_cash_by_date: settled_by_date,
                        accrued_cash: account.accrued_cash,
                        gross_position_value: account.gross_position_value,
                        equity_with_loan: account.equity_with_loan,
                        available_funds: account.available_funds,
                        excess_liquidity: account.excess_liquidity,
                        daily_pnl: pnl.and_then(|p| p.daily),
                        broker_unrealized_pnl: pnl.and_then(|p| p.unrealized),
                        broker_realized_pnl: pnl.and_then(|p| p.realized),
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
        let conn = Connection::open(&path).unwrap();
        ensure_schema(&conn).unwrap();
        upsert_position(&conn, &pos(1, 100)).unwrap();
        upsert_position(&conn, &pos(2, 100)).unwrap();
        let mut changed = pos(1, 200);
        changed.market_price = 90.0;
        upsert_position(&conn, &changed).unwrap();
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
        let conn = Connection::open(&path).unwrap();
        ensure_schema(&conn).unwrap();
        assert!(load_account(&conn).unwrap().is_none());
        upsert_account(
            &conn,
            &StoredAccount {
                net_liquidation: 20000.0,
                cash: 500.0,
                currency: "EUR".to_string(),
                synced_at: 100,
                ..Default::default()
            },
        )
        .unwrap();
        upsert_account(
            &conn,
            &StoredAccount {
                net_liquidation: 21000.0,
                cash: 600.0,
                currency: "EUR".to_string(),
                synced_at: 200,
                ..Default::default()
            },
        )
        .unwrap();
        let account = load_account(&conn).unwrap().unwrap();
        assert_eq!(account.net_liquidation, 21000.0);
        assert_eq!(account.synced_at, 200);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn account_extra_tags_round_trip_and_migrate() {
        let path = std::env::temp_dir().join("fire-sync-account-tags.sqlite");
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).unwrap();
        // Simulate an old database: the table without the newer columns, and a
        // row written before the migration — it must read back as nulls.
        conn.execute_batch(
            "CREATE TABLE account_snapshot (
                id               INTEGER PRIMARY KEY CHECK (id = 1),
                net_liquidation  REAL    NOT NULL,
                cash             REAL    NOT NULL,
                currency         TEXT    NOT NULL,
                synced_at        INTEGER NOT NULL
            );
            INSERT INTO account_snapshot (id, net_liquidation, cash, currency, synced_at)
            VALUES (1, 1.0, 1.0, 'EUR', 1);",
        )
        .unwrap();
        // ensure_schema migrates the old table in place.
        ensure_schema(&conn).unwrap();
        let old = load_account(&conn).unwrap().unwrap();
        assert_eq!(old.net_liquidation, 1.0);
        assert_eq!(old.settled_cash, None);
        assert_eq!(old.daily_pnl, None);
        upsert_account(
            &conn,
            &StoredAccount {
                net_liquidation: 20000.0,
                cash: 500.0,
                currency: "EUR".to_string(),
                synced_at: 100,
                buying_power: Some(500.0),
                settled_cash: Some(300.0),
                settled_cash_by_date: Some("20261218:300.00".to_string()),
                accrued_cash: Some(1.5),
                gross_position_value: Some(19500.0),
                equity_with_loan: Some(20000.0),
                available_funds: Some(500.0),
                excess_liquidity: Some(500.0),
                daily_pnl: Some(2.5),
                broker_unrealized_pnl: Some(6.0),
                broker_realized_pnl: Some(0.0),
            },
        )
        .unwrap();
        let account = load_account(&conn).unwrap().unwrap();
        assert_eq!(account.settled_cash, Some(300.0));
        assert_eq!(
            account.settled_cash_by_date.as_deref(),
            Some("20261218:300.00")
        );
        assert_eq!(account.accrued_cash, Some(1.5));
        assert_eq!(account.gross_position_value, Some(19500.0));
        assert_eq!(account.equity_with_loan, Some(20000.0));
        assert_eq!(account.available_funds, Some(500.0));
        assert_eq!(account.excess_liquidity, Some(500.0));
        assert_eq!(account.daily_pnl, Some(2.5));
        assert_eq!(account.broker_unrealized_pnl, Some(6.0));
        assert_eq!(account.broker_realized_pnl, Some(0.0));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn interval_comes_from_settings_with_a_floor_of_one() {
        let path = std::env::temp_dir().join("fire-sync-interval.sqlite");
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).unwrap();
        settings::ensure_schema(&conn).unwrap();
        assert_eq!(interval_secs(&conn), DEFAULT_INTERVAL_MINUTES * 60);
        settings::set(&conn, INTERVAL_MINUTES, "0").unwrap();
        assert_eq!(interval_secs(&conn), DEFAULT_INTERVAL_MINUTES * 60);
        settings::set(&conn, INTERVAL_MINUTES, "15").unwrap();
        assert_eq!(interval_secs(&conn), 900);
        std::fs::remove_file(path).ok();
    }
}
