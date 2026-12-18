//! The `securities` table and the job that keeps it current.
//!
//! fire persists *stable reference data* for each security it holds — identity
//! (conid, symbol, ISIN, CUSIP), description, classification, and venue — in a
//! local SQLite database. Position size, market price, and P&L are deliberately
//! **not** stored; those are read live from the broker whenever they are needed.
//!
//! [`sync_job`] is fire's first heartbeat job: every [`INTERVAL`] it refreshes
//! the table from live broker data. Re-running is safe — rows are upserted on
//! `conid`, so the table tracks current holdings without ever duplicating.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{Broker, IbkrBroker, SecurityDetails};
use crate::scheduler::Job;

/// The `securities` schema: one row per held security, stable reference data
/// only. Position, price, and P&L live in the broker, not here.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS securities (
    conid         INTEGER PRIMARY KEY,
    symbol        TEXT    NOT NULL,
    isin          TEXT    NOT NULL,
    cusip         TEXT,
    long_name     TEXT    NOT NULL,
    security_type TEXT    NOT NULL,
    industry      TEXT    NOT NULL,
    category      TEXT    NOT NULL,
    subcategory   TEXT    NOT NULL,
    stock_type    TEXT    NOT NULL,
    exchange      TEXT    NOT NULL,
    currency      TEXT    NOT NULL,
    time_zone_id  TEXT    NOT NULL,
    size_increment REAL,
    suggested_size_increment REAL,
    allow_buy  INTEGER NOT NULL DEFAULT 1,
    allow_sell INTEGER NOT NULL DEFAULT 1,
    venue_override TEXT
);";

/// Databases written before the size-rule columns existed get them once; a
/// fresh one already carries them above. The abandoned user-step column is
/// dropped where an earlier build left it behind.
const MIGRATIONS: [&str; 6] = [
    "ALTER TABLE securities ADD COLUMN size_increment REAL",
    "ALTER TABLE securities ADD COLUMN suggested_size_increment REAL",
    "ALTER TABLE securities DROP COLUMN user_step",
    "ALTER TABLE securities ADD COLUMN allow_buy INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE securities ADD COLUMN allow_sell INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE securities ADD COLUMN venue_override TEXT",
];

/// The per-security trade switches — Sentinel's allow_buy / allow_sell. A
/// name with allow_buy off is never bought; with allow_sell off it is never
/// sold (neither by a lifecycle exit nor as a funding source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecuritySwitches {
    pub allow_buy: bool,
    pub allow_sell: bool,
}

/// Every security's switches, keyed by conid.
pub fn load_switches(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, SecuritySwitches>> {
    let mut stmt = conn.prepare("SELECT conid, allow_buy, allow_sell FROM securities")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i32>(0)?,
            SecuritySwitches {
                allow_buy: row.get::<_, i64>(1)? != 0,
                allow_sell: row.get::<_, i64>(2)? != 0,
            },
        ))
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// Set one or both switches for a conid. Returns `Ok(false)` when fire does
/// not know the conid — a switch for an unknown security is refused, not
/// stored against a row that does not exist.
pub fn set_switches(
    conn: &Connection,
    conid: i32,
    allow_buy: Option<bool>,
    allow_sell: Option<bool>,
) -> rusqlite::Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM securities WHERE conid = ?1",
        params![conid],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    if let Some(v) = allow_buy {
        conn.execute(
            "UPDATE securities SET allow_buy = ?2 WHERE conid = ?1",
            params![conid, v as i64],
        )?;
    }
    if let Some(v) = allow_sell {
        conn.execute(
            "UPDATE securities SET allow_sell = ?2 WHERE conid = ?1",
            params![conid, v as i64],
        )?;
    }
    Ok(true)
}

/// Set or clear the venue override for a conid (`None` clears it, back to
/// the broker's primary exchange). Returns `Ok(false)` for an unknown conid.
/// The sync upsert never touches this column, so the choice survives re-syncs.
pub fn set_venue_override(
    conn: &Connection,
    conid: i32,
    exchange: Option<&str>,
) -> rusqlite::Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM securities WHERE conid = ?1",
        params![conid],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    conn.execute(
        "UPDATE securities SET venue_override = ?2 WHERE conid = ?1",
        params![conid, exchange],
    )?;
    Ok(true)
}

/// Create the table where missing and add the later columns where absent.
pub fn ensure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    for migration in MIGRATIONS {
        if let Err(e) = conn.execute_batch(migration) {
            let msg = e.to_string();
            if !msg.contains("duplicate column name") && !msg.contains("no such column") {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// The step fire should trade this name in: IBKR's suggested step, otherwise
/// one share — never finer than the exchange's hard increment.
pub fn effective_step(d: &SecurityDetails) -> f64 {
    let mut step = d.suggested_size_increment.unwrap_or(1.0);
    if let Some(hard) = d.size_increment {
        step = step.max(hard);
    }
    step
}

/// How often the sync job refreshes the table.
const INTERVAL: Duration = Duration::from_secs(30 * 60);

/// The broker client id this job connects with. Must be unique per connection:
/// 100 is ibg-controller, 101 the fire app, 102+ are probes and tools.
const CLIENT_ID: i32 = 108;

/// Upsert reference rows into an open `securities` table. Atomic — all rows land
/// or none do. Returns the number of rows written.
pub fn upsert(conn: &mut Connection, rows: &[SecurityDetails]) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    let n = upsert_in_tx(&tx, rows)?;
    tx.commit()?;
    Ok(n)
}

/// The upsert body, usable inside a larger transaction — the watchlist add
/// writes its own row and the reference data atomically, so the two tables
/// never disagree about what fire knows.
pub fn upsert_in_tx(
    tx: &rusqlite::Transaction<'_>,
    rows: &[SecurityDetails],
) -> rusqlite::Result<usize> {
    for r in rows {
        tx.execute(
            "INSERT INTO securities
                (conid, symbol, isin, cusip, long_name, security_type, industry,
                 category, subcategory, stock_type, exchange, currency, time_zone_id,
                 size_increment, suggested_size_increment)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(conid) DO UPDATE SET
                symbol        = excluded.symbol,
                isin          = excluded.isin,
                cusip         = excluded.cusip,
                long_name     = excluded.long_name,
                security_type = excluded.security_type,
                industry      = excluded.industry,
                category      = excluded.category,
                subcategory   = excluded.subcategory,
                stock_type    = excluded.stock_type,
                exchange      = excluded.exchange,
                currency      = excluded.currency,
                time_zone_id  = excluded.time_zone_id,
                size_increment = excluded.size_increment,
                suggested_size_increment = excluded.suggested_size_increment",
            params![
                r.conid,
                r.symbol,
                r.isin,
                r.cusip,
                r.long_name,
                r.security_type,
                r.industry,
                r.category,
                r.subcategory,
                r.stock_type,
                r.exchange,
                r.currency,
                r.time_zone_id,
                r.size_increment,
                r.suggested_size_increment,
            ],
        )?;
    }
    Ok(rows.len())
}

/// Load every row of the `securities` table, ordered by symbol.
pub fn load_all(conn: &Connection) -> rusqlite::Result<Vec<SecurityDetails>> {
    let mut stmt = conn.prepare(
        "SELECT conid, symbol, isin, cusip, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id,
                size_increment, suggested_size_increment, venue_override
         FROM securities
         ORDER BY symbol",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SecurityDetails {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            isin: row.get(2)?,
            cusip: row.get(3)?,
            long_name: row.get(4)?,
            security_type: row.get(5)?,
            industry: row.get(6)?,
            category: row.get(7)?,
            subcategory: row.get(8)?,
            stock_type: row.get(9)?,
            currency: row.get(11)?,
            time_zone_id: row.get(12)?,
            size_increment: row.get(13)?,
            suggested_size_increment: row.get(14)?,
            // The effective venue: the override when the user set one
            // (e.g. a listing whose primary venue has no data subscription),
            // else the broker's primary exchange.
            exchange: row
                .get::<_, Option<String>>(15)?
                .unwrap_or_else(|| row.get(10).unwrap()),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Build fire's first heartbeat job: every [`INTERVAL`], connect to the broker,
/// read the reference data for everything held, and upsert it into the
/// `securities` table at `db_path`.
///
/// The job opens its own broker connection per run and closes it afterwards, so
/// a gateway restart heals itself on the next tick and there is no shared state
/// for concurrent jobs to contend over. `addr` is the broker API socket, e.g.
/// `"127.0.0.1:4001"`.
pub fn sync_job(addr: String, db_path: String) -> Job {
    Job {
        name: "securities_sync",
        interval: INTERVAL,
        requires: vec![],
        timeout: None,
        body: Arc::new(move || {
            let addr = addr.clone();
            let db_path = db_path.clone();
            Box::pin(async move {
                // A fresh connection each run: self-healing after any gateway
                // restart, and no state shared with other jobs.
                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let details = broker.security_details().await?;

                let mut conn = Connection::open(&db_path)?;
                ensure(&conn)?;
                let n = upsert(&mut conn, &details)?;
                println!("securities_sync: upserted {n} securities into {db_path}");
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upsert and load must round-trip every column, including the nullable
    /// CUSIP, and a second upsert must update rather than duplicate. The test
    /// data is deliberately fictional.
    #[test]
    fn upsert_then_load_round_trips() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();

        let rows = vec![SecurityDetails {
            conid: 424242,
            symbol: "FAKE".into(),
            isin: "TESTNOTREAL".into(),
            cusip: None,
            long_name: "Fictional Holdings".into(),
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
        }];
        assert_eq!(upsert(&mut conn, &rows).unwrap(), 1);
        assert_eq!(load_all(&conn).unwrap(), rows);

        let mut changed = rows[0].clone();
        changed.long_name = "Fictional Holdings II".into();
        upsert(&mut conn, &[changed]).unwrap();
        let loaded = load_all(&conn).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].long_name, "Fictional Holdings II");
    }
}

#[cfg(test)]
mod switches_tests {
    use super::*;

    fn conn_with_one_security() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure(&conn).unwrap();
        conn.execute(
            "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id)
             VALUES (1, 'ACME', 'XX0000000000', 'Acme Corp', 'STK', 'Tech', 'Software', '',
                'COMMON', 'IBIS', 'EUR', 'MET')",
            [],
        )
        .unwrap();
        conn
    }

    #[test]
    fn switches_default_to_allowed() {
        let conn = conn_with_one_security();
        let sw = load_switches(&conn).unwrap();
        assert_eq!(
            sw.get(&1),
            Some(&SecuritySwitches {
                allow_buy: true,
                allow_sell: true
            })
        );
    }

    #[test]
    fn switches_round_trip_and_partial_update() {
        let conn = conn_with_one_security();
        assert!(set_switches(&conn, 1, Some(false), None).unwrap());
        let sw = load_switches(&conn).unwrap();
        assert!(!sw.get(&1).unwrap().allow_buy);
        assert!(sw.get(&1).unwrap().allow_sell, "untouched switch stays");
        assert!(set_switches(&conn, 1, None, Some(false)).unwrap());
        let sw = load_switches(&conn).unwrap();
        assert_eq!(
            sw.get(&1),
            Some(&SecuritySwitches {
                allow_buy: false,
                allow_sell: false
            })
        );
    }

    #[test]
    fn unknown_conid_is_refused_not_stored() {
        let conn = conn_with_one_security();
        assert!(!set_switches(&conn, 999, Some(false), Some(false)).unwrap());
        assert!(!load_switches(&conn).unwrap().contains_key(&999));
    }
}

#[cfg(test)]
mod venue_tests {
    use super::*;

    fn conn_with_one_security() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure(&conn).unwrap();
        conn.execute(
            "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id)
             VALUES (1, 'ZZZ', 'ZZ0000000001', 'Test Oyj', 'STK', 'Tech', 'Hardware', '',
                'COMMON', 'HEX', 'EUR', 'EET')",
            [],
        )
        .unwrap();
        conn
    }

    #[test]
    fn override_applies_in_load_all_and_clear_restores_primary() {
        let conn = conn_with_one_security();
        assert_eq!(load_all(&conn).unwrap()[0].exchange, "HEX");
        assert!(set_venue_override(&conn, 1, Some("GETTEX")).unwrap());
        assert_eq!(
            load_all(&conn).unwrap()[0].exchange,
            "GETTEX",
            "override wins"
        );
        // the primary column itself is untouched
        let primary: String = conn
            .query_row("SELECT exchange FROM securities WHERE conid = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(primary, "HEX");
        assert!(set_venue_override(&conn, 1, None).unwrap());
        assert_eq!(
            load_all(&conn).unwrap()[0].exchange,
            "HEX",
            "cleared back to primary"
        );
    }

    #[test]
    fn venue_override_unknown_conid_refused() {
        let conn = conn_with_one_security();
        assert!(!set_venue_override(&conn, 42, Some("GETTEX")).unwrap());
    }
}
