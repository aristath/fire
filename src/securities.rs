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
const SCHEMA: &str = "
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
    time_zone_id  TEXT    NOT NULL
);";

/// How often the sync job refreshes the table.
const INTERVAL: Duration = Duration::from_secs(30 * 60);

/// The broker client id this job connects with. Must be unique per connection:
/// 100 is ibg-controller, 101 the fire app, 102+ are probes and tools.
const CLIENT_ID: i32 = 108;

/// Upsert reference rows into an open `securities` table. Atomic — all rows land
/// or none do. Returns the number of rows written.
pub fn upsert(conn: &mut Connection, rows: &[SecurityDetails]) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    for r in rows {
        tx.execute(
            "INSERT INTO securities
                (conid, symbol, isin, cusip, long_name, security_type, industry,
                 category, subcategory, stock_type, exchange, currency, time_zone_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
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
                time_zone_id  = excluded.time_zone_id",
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
            ],
        )?;
    }
    tx.commit()?;
    Ok(rows.len())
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
                conn.execute_batch(SCHEMA)?;
                let n = upsert(&mut conn, &details)?;
                println!("securities_sync: upserted {n} securities into {db_path}");
                Ok(())
            })
        }),
    }
}
