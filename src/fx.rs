//! The `fx_rates` table and the job that keeps it current.
//!
//! fire thinks in one currency — the account's base, EUR — so every monetary
//! number that leaves the server is converted to EUR. The rates for that
//! conversion live here: one row per currency-pair direction, refreshed every
//! [`INTERVAL`] by [`sync_job`].
//!
//! IBKR quotes only some directions of a pair directly (EUR/USD, USD/HKD,
//! EUR/HKD — the inverses resolve to "no security definition"). The job
//! therefore stores each fetched rate *and its reciprocal* in one transaction,
//! so every lookup is a plain read and no caller ever has to invert a rate.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::broker::{Broker, FxPair, FxRate, IbkrBroker};
use crate::scheduler::Job;

/// Convert a monetary amount from one currency into the display currency
/// (EUR) using stored rates. `None` when no rate exists for the pair — a
/// missing rate must show as a dash, never as a wrong number.
pub fn to_eur(
    value: f64,
    currency: &str,
    rates: &std::collections::HashMap<(String, String), f64>,
) -> Option<f64> {
    if currency == "EUR" {
        return Some(value);
    }
    rates
        .get(&(currency.to_string(), "EUR".to_string()))
        .map(|rate| value * rate)
}

/// The inverse of [`to_eur`]: euros into `currency` at the stored rate.
pub fn from_eur(
    value_eur: f64,
    currency: &str,
    rates: &std::collections::HashMap<(String, String), f64>,
) -> Option<f64> {
    if currency == "EUR" {
        return Some(value_eur);
    }
    rates
        .get(&(currency.to_string(), "EUR".to_string()))
        .and_then(|rate| (*rate > 0.0).then(|| value_eur / rate))
}

/// The `fx_rates` schema: one row per currency-pair direction. `rate` is the
/// number of `quote` units per one `base` unit; `fetched_at` is Unix seconds,
/// so the table can answer "how stale are these rates?" from one source.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS fx_rates (
    base       TEXT    NOT NULL,
    quote      TEXT    NOT NULL,
    rate       REAL    NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (base, quote)
);";

/// How often the sync job refreshes the rates.
const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The broker client id this job connects with. Must be unique per connection:
/// 100 is ibg-controller, 108 securities_sync, 110+ the web layer.
const CLIENT_ID: i32 = 109;

/// The pair directions IBKR quotes directly. The inverses of these are stored
/// alongside them by [`sync_job`], which is what fills the whole set fire
/// needs: every direction of every currency pair the account touches. Extend
/// this list when a new currency enters the account.
const QUOTED: &[(&str, &str)] = &[("EUR", "HKD"), ("EUR", "USD"), ("USD", "HKD")];

/// Upsert fetched rates and their reciprocals into an open `fx_rates` table.
/// Atomic — all rows land or none do. Returns the number of rows written.
pub fn upsert(conn: &mut Connection, rates: &[FxRate], fetched_at: i64) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    let mut written = 0;
    for r in rates {
        // The fetched direction and its reciprocal, in one transaction, so the
        // two never disagree about which run produced them.
        for (base, quote, rate) in [
            (r.base.as_str(), r.quote.as_str(), r.rate),
            (r.quote.as_str(), r.base.as_str(), 1.0 / r.rate),
        ] {
            tx.execute(
                "INSERT INTO fx_rates (base, quote, rate, fetched_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(base, quote) DO UPDATE SET
                    rate       = excluded.rate,
                    fetched_at = excluded.fetched_at",
                params![base, quote, rate, fetched_at],
            )?;
            written += 1;
        }
    }
    tx.commit()?;
    Ok(written)
}

/// Load every stored rate as `(base, quote) -> rate`.
pub fn load_rates(conn: &Connection) -> rusqlite::Result<HashMap<(String, String), f64>> {
    let mut stmt = conn.prepare("SELECT base, quote, rate FROM fx_rates")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, f64>(2)?,
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (base, quote, rate) = row?;
        out.insert((base, quote), rate);
    }
    Ok(out)
}

/// Build fire's FX heartbeat job: every [`INTERVAL`], connect to the broker,
/// fetch the quoted pair directions, and upsert them plus their reciprocals
/// into the `fx_rates` table at `db_path`.
///
/// Like [`crate::securities::sync_job`], the job opens its own broker
/// connection per run and closes it afterwards, so a gateway restart heals
/// itself on the next tick. `addr` is the broker API socket, e.g.
/// `"127.0.0.1:4001"`.
pub fn sync_job(addr: String, db_path: String) -> Job {
    Job {
        name: "fx_sync",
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
                let pairs: Vec<FxPair> = QUOTED
                    .iter()
                    .map(|(base, quote)| FxPair {
                        base: (*base).to_string(),
                        quote: (*quote).to_string(),
                    })
                    .collect();
                let rates = broker.fx_rates(&pairs).await?;

                let fetched_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let mut conn = Connection::open(&db_path)?;
                conn.execute_batch(SCHEMA)?;
                let n = upsert(&mut conn, &rates, fetched_at)?;
                println!("fx_sync: upserted {n} fx rates into {db_path}");
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fetched rate must land alongside its reciprocal, and a second sync
    /// must update rather than duplicate. The test rates are fictional.
    #[test]
    fn upsert_stores_rates_and_reciprocals() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();

        let rates = vec![FxRate {
            base: "EUR".into(),
            quote: "XXX".into(),
            rate: 8.0,
        }];
        assert_eq!(upsert(&mut conn, &rates, 100).unwrap(), 2);

        let loaded = load_rates(&conn).unwrap();
        assert_eq!(
            loaded.get(&("EUR".into(), "XXX".into())).copied(),
            Some(8.0)
        );
        assert_eq!(
            loaded.get(&("XXX".into(), "EUR".into())).copied(),
            Some(0.125)
        );

        upsert(&mut conn, &rates, 200).unwrap();
        assert_eq!(load_rates(&conn).unwrap().len(), 2);
    }

    /// The three quoted directions must fill all six stored directions of the
    /// currencies fire trades in.
    #[test]
    fn quoted_directions_fill_every_stored_direction() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();

        let rates: Vec<FxRate> = QUOTED
            .iter()
            .enumerate()
            .map(|(i, (base, quote))| FxRate {
                base: (*base).to_string(),
                quote: (*quote).to_string(),
                rate: 2.0 + i as f64,
            })
            .collect();
        assert_eq!(upsert(&mut conn, &rates, 100).unwrap(), QUOTED.len() * 2);
        assert_eq!(load_rates(&conn).unwrap().len(), QUOTED.len() * 2);
    }
}
