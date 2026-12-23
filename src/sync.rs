use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::broker::{Broker, IbkrBroker};
use crate::scheduler::Job;
use crate::settings;

pub const CLIENT_ID: i32 = 122;

pub const DEFAULT_INTERVAL_MINUTES: i64 = 5;

const TICK: Duration = Duration::from_secs(60);

pub const INTERVAL_MINUTES: &str = "sync_interval_minutes";

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS account_snapshot (
    id               INTEGER PRIMARY KEY CHECK (id = 1),
    net_liquidation  REAL    NOT NULL,
    cash             REAL    NOT NULL,
    currency         TEXT    NOT NULL,
    synced_at        INTEGER NOT NULL
);",
    )?;
    crate::securities::ensure(conn)?;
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

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct StoredPosition {
    pub conid: i32,
    pub quantity: f64,
    pub average_cost: f64,
    pub market_price: f64,
    pub currency: String,
    pub market_value: f64,
    pub unrealized_pnl: f64,
    pub realized_pnl: f64,
    pub synced_at: i64,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_unrealized_pnl: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_realized_pnl: Option<f64>,
}

pub fn upsert_position(conn: &Connection, pos: &StoredPosition) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE securities SET
            position_quantity       = ?2,
            position_average_cost   = ?3,
            position_market_price   = ?4,
            position_currency       = ?5,
            position_market_value   = ?6,
            position_unrealized_pnl = ?7,
            position_realized_pnl   = ?8,
            position_synced_at      = ?9
         WHERE conid = ?1",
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

pub fn load_positions(conn: &Connection) -> rusqlite::Result<Vec<StoredPosition>> {
    let mut stmt = conn.prepare(
        "SELECT conid, position_quantity, position_average_cost, position_market_price,
                position_currency, position_market_value, position_unrealized_pnl,
                position_realized_pnl, position_synced_at
         FROM securities
         WHERE position_quantity IS NOT NULL
         ORDER BY conid",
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

pub fn due(synced_at: Option<i64>, now: i64, interval_secs: i64) -> bool {
    match synced_at {
        None => true,
        Some(t) => now - t >= interval_secs,
    }
}

pub fn interval_secs(conn: &Connection) -> i64 {
    let minutes = settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| *m > 0)
        .unwrap_or(DEFAULT_INTERVAL_MINUTES);
    minutes * 60
}

fn match_positions(
    holdings: &[crate::broker::Position],
    by_conid: &HashMap<i32, String>,
    now: i64,
) -> (Vec<StoredPosition>, Vec<String>) {
    let mut stored = Vec::with_capacity(holdings.len());
    let mut skipped_symbols = Vec::new();
    for h in holdings {
        let conid = h.security.conid.filter(|c| *c > 0);
        match conid.and_then(|c| by_conid.get(&c).map(|currency| (c, currency))) {
            Some((conid, currency)) => stored.push(StoredPosition {
                conid,
                quantity: h.quantity,
                average_cost: h.average_cost,
                market_price: h.market_price,
                currency: currency.clone(),
                market_value: h.market_value,
                unrealized_pnl: h.unrealized_pnl,
                realized_pnl: h.realized_pnl,
                synced_at: now,
            }),
            None => skipped_symbols.push(h.security.symbol.clone()),
        }
    }
    (stored, skipped_symbols)
}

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
                let pnl = broker.account_pnl().await.ok();
                let settled_by_date = broker.account_values().await.ok().and_then(|rows| {
                    rows.iter()
                        .find(|r| r.tag == "SettledCashByDate" && r.currency == "BASE")
                        .or_else(|| rows.iter().find(|r| r.tag == "SettledCashByDate"))
                        .map(|r| r.value.clone())
                });
                let holdings = broker.holdings().await?;

                let mut by_conid: HashMap<i32, String> = HashMap::new();
                {
                    let mut stmt = conn.prepare("SELECT conid, currency FROM securities")?;
                    let rows = stmt.query_map([], |row| {
                        Ok((row.get::<_, i32>(0)?, row.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (conid, currency) = row?;
                        by_conid.insert(conid, currency);
                    }
                }
                let (stored, skipped_symbols) = match_positions(&holdings, &by_conid, now);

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
                    "broker_sync: stored {} positions + account at {now} (skipped {} unknown: {})",
                    stored.len(),
                    skipped_symbols.len(),
                    skipped_symbols.join(", ")
                );
                Ok(())
            })
        }),
    }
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

    fn holding(conid: Option<i32>, symbol: &str, exchange: &str) -> crate::broker::Position {
        crate::broker::Position {
            security: crate::broker::Security {
                symbol: symbol.to_string(),
                exchange: exchange.to_string(),
                conid,
            },
            quantity: 3.0,
            average_cost: 50.0,
            market_price: 52.0,
            market_value: 156.0,
            unrealized_pnl: 6.0,
            realized_pnl: 0.0,
        }
    }

    #[test]
    fn positions_match_by_conid_not_by_name_pair() {
        let mut by_conid = HashMap::new();
        by_conid.insert(36771903, "EUR".to_string());
        by_conid.insert(29816875, "EUR".to_string());

        let holdings = vec![
            holding(Some(36771903), "MOH", "ATH"),
            holding(Some(29816875), "NOKIA", "HEX"),
            holding(Some(999999), "GHOST", "SMART"),
            holding(None, "NOCONID", "SMART"),
        ];
        let (stored, skipped) = match_positions(&holdings, &by_conid, 1000);

        assert_eq!(
            stored.len(),
            2,
            "conid matches store even when venues differ"
        );
        assert_eq!(stored[0].conid, 36771903);
        assert_eq!(stored[0].currency, "EUR");
        assert_eq!(stored[0].synced_at, 1000);
        assert_eq!(stored[1].conid, 29816875);
        assert_eq!(
            skipped,
            vec!["GHOST".to_string(), "NOCONID".to_string()],
            "unknown or missing conids are skipped and reported by symbol"
        );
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
        for conid in [1, 2] {
            let detail = crate::broker::SecurityDetails {
                conid,
                symbol: format!("S{conid}"),
                isin: format!("TEST{conid}"),
                cusip: None,
                long_name: format!("Security {conid}"),
                security_type: "STK".into(),
                industry: "Test".into(),
                category: "Test".into(),
                subcategory: "Test".into(),
                stock_type: "Common".into(),
                exchange: "TEST".into(),
                currency: "EUR".into(),
                time_zone_id: "Europe/Test".into(),
                size_increment: None,
                suggested_size_increment: None,
            };
            crate::securities::upsert(&mut conn, &[detail]).unwrap();
        }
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
