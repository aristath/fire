use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::broker::{Broker, FxPair, FxRate, IbkrBroker};
use crate::scheduler::Job;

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

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS fx_rates (
    base       TEXT    NOT NULL,
    quote      TEXT    NOT NULL,
    rate       REAL    NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (base, quote)
);";

const INTERVAL: Duration = Duration::from_secs(60 * 60);

const CLIENT_ID: i32 = 109;

const QUOTED: &[(&str, &str)] = &[("EUR", "HKD"), ("EUR", "USD"), ("USD", "HKD")];

pub fn upsert(conn: &mut Connection, rates: &[FxRate], fetched_at: i64) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    let mut written = 0;
    for r in rates {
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
