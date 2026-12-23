use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{Broker, IbkrBroker, SecurityDetails};
use crate::scheduler::Job;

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
    venue_override TEXT,
    manual_bias REAL NOT NULL DEFAULT 0,
    manual_bias_at INTEGER,
    exiting INTEGER NOT NULL DEFAULT 0,
    conviction_score REAL,
    conviction_rationale TEXT,
    conviction_updated_at INTEGER,
    conviction_ideal_weight REAL,
    contrarian_score REAL,
    contrarian_bundle TEXT,
    contrarian_computed_at INTEGER,
    opportunity_score REAL,
    opportunity_reasoning TEXT,
    opportunity_dimensions TEXT,
    opportunity_fetched_at INTEGER,
    position_quantity REAL,
    position_average_cost REAL,
    position_market_price REAL,
    position_currency TEXT,
    position_market_value REAL,
    position_unrealized_pnl REAL,
    position_realized_pnl REAL,
    position_synced_at INTEGER,
    price_value REAL,
    price_currency TEXT,
    price_fetched_at INTEGER,
    timing_score REAL,
    timing_reasoning TEXT,
    timing_as_of INTEGER
);";

const MIGRATIONS: [&str; 34] = [
    "ALTER TABLE securities ADD COLUMN size_increment REAL",
    "ALTER TABLE securities ADD COLUMN suggested_size_increment REAL",
    "ALTER TABLE securities DROP COLUMN user_step",
    "ALTER TABLE securities ADD COLUMN allow_buy INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE securities ADD COLUMN allow_sell INTEGER NOT NULL DEFAULT 1",
    "ALTER TABLE securities ADD COLUMN venue_override TEXT",
    "ALTER TABLE securities ADD COLUMN conviction_score REAL",
    "ALTER TABLE securities ADD COLUMN conviction_rationale TEXT",
    "ALTER TABLE securities ADD COLUMN conviction_updated_at INTEGER",
    "ALTER TABLE securities ADD COLUMN conviction_ideal_weight REAL",
    "ALTER TABLE securities ADD COLUMN contrarian_score REAL",
    "ALTER TABLE securities ADD COLUMN contrarian_bundle TEXT",
    "ALTER TABLE securities ADD COLUMN contrarian_computed_at INTEGER",
    "ALTER TABLE securities ADD COLUMN opportunity_score REAL",
    "ALTER TABLE securities ADD COLUMN opportunity_reasoning TEXT",
    "ALTER TABLE securities ADD COLUMN opportunity_dimensions TEXT",
    "ALTER TABLE securities ADD COLUMN opportunity_fetched_at INTEGER",
    "ALTER TABLE securities ADD COLUMN position_quantity REAL",
    "ALTER TABLE securities ADD COLUMN position_average_cost REAL",
    "ALTER TABLE securities ADD COLUMN position_market_price REAL",
    "ALTER TABLE securities ADD COLUMN position_currency TEXT",
    "ALTER TABLE securities ADD COLUMN position_market_value REAL",
    "ALTER TABLE securities ADD COLUMN position_unrealized_pnl REAL",
    "ALTER TABLE securities ADD COLUMN position_realized_pnl REAL",
    "ALTER TABLE securities ADD COLUMN position_synced_at INTEGER",
    "ALTER TABLE securities ADD COLUMN price_value REAL",
    "ALTER TABLE securities ADD COLUMN price_currency TEXT",
    "ALTER TABLE securities ADD COLUMN price_fetched_at INTEGER",
    "ALTER TABLE securities ADD COLUMN timing_score REAL",
    "ALTER TABLE securities ADD COLUMN timing_reasoning TEXT",
    "ALTER TABLE securities ADD COLUMN timing_as_of INTEGER",
    "ALTER TABLE securities ADD COLUMN manual_bias REAL NOT NULL DEFAULT 0",
    "ALTER TABLE securities ADD COLUMN manual_bias_at INTEGER",
    "ALTER TABLE securities ADD COLUMN exiting INTEGER NOT NULL DEFAULT 0",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecuritySwitches {
    pub allow_buy: bool,
    pub allow_sell: bool,
}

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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ManualBias {
    pub value: f64,
    pub updated_at: i64,
}

pub fn load_manual_biases(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, ManualBias>> {
    let mut stmt = conn.prepare(
        "SELECT conid, manual_bias, manual_bias_at
         FROM securities
         WHERE manual_bias != 0 AND manual_bias_at IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i32>(0)?,
            ManualBias {
                value: row.get(1)?,
                updated_at: row.get(2)?,
            },
        ))
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn nudge_manual_bias(
    conn: &Connection,
    conid: i32,
    delta: f64,
    now: i64,
) -> rusqlite::Result<Option<ManualBias>> {
    let changed = conn.execute(
        "UPDATE securities
         SET manual_bias = manual_bias + ?2, manual_bias_at = ?3
         WHERE conid = ?1",
        params![conid, delta, now],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let (value, updated_at) = conn.query_row(
        "SELECT manual_bias, manual_bias_at FROM securities WHERE conid = ?1",
        params![conid],
        |row| Ok((row.get::<_, f64>(0)?, row.get::<_, i64>(1)?)),
    )?;
    Ok(Some(ManualBias { value, updated_at }))
}

pub fn consume_manual_sell(conn: &Connection, conid: i32, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE securities
         SET manual_bias = CASE
                WHEN manual_bias > -1.0 THEN 0.0
                ELSE manual_bias + 1.0
             END,
             manual_bias_at = ?2
         WHERE conid = ?1 AND manual_bias < 0",
        params![conid, now],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingExit {
    pub conid: i32,
    pub quantity: f64,
    pub allow_sell: bool,
}

pub fn load_exiting(conn: &Connection) -> rusqlite::Result<Vec<i32>> {
    let mut stmt = conn.prepare("SELECT conid FROM securities WHERE exiting = 1 ORDER BY conid")?;
    let rows = stmt.query_map([], |row| row.get::<_, i32>(0))?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn pending_exits(conn: &Connection) -> rusqlite::Result<Vec<PendingExit>> {
    let mut stmt = conn.prepare(
        "SELECT conid, position_quantity, allow_sell
         FROM securities
         WHERE exiting = 1
           AND position_quantity IS NOT NULL
           AND position_quantity > 0
         ORDER BY conid",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PendingExit {
            conid: row.get(0)?,
            quantity: row.get(1)?,
            allow_sell: row.get::<_, i64>(2)? != 0,
        })
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

pub fn mark_exiting(conn: &Connection, conid: i32) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE securities
         SET exiting = 1, manual_bias = 0, manual_bias_at = NULL
         WHERE conid = ?1",
        params![conid],
    )?;
    Ok(changed > 0)
}

pub fn remove_security(conn: &Connection, conid: i32) -> rusqlite::Result<bool> {
    let known: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM securities WHERE conid = ?1",
        params![conid],
        |r| r.get(0),
    )?;
    if !known {
        return Ok(false);
    }
    for table in [
        "watchlist",
        "planner_plan",
        "planner_sells",
        "position_state",
        "prices",
    ] {
        let exists: bool = conn.query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table],
            |r| r.get(0),
        )?;
        if exists {
            conn.execute(
                &format!("DELETE FROM {table} WHERE conid = ?1"),
                params![conid],
            )?;
        }
    }
    conn.execute("DELETE FROM securities WHERE conid = ?1", params![conid])?;
    Ok(true)
}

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
    let has_convictions_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'convictions'",
        [],
        |r| r.get(0),
    )?;
    if has_convictions_table {
        conn.execute_batch(
            "UPDATE securities SET
                conviction_score = (SELECT score FROM convictions WHERE convictions.conid = securities.conid),
                conviction_rationale = (SELECT rationale FROM convictions WHERE convictions.conid = securities.conid),
                conviction_updated_at = (SELECT updated_at FROM convictions WHERE convictions.conid = securities.conid),
                conviction_ideal_weight = (SELECT ideal_weight FROM convictions WHERE convictions.conid = securities.conid);
             DROP TABLE convictions;",
        )?;
    }
    let has_contrarian_signals_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'contrarian_signals'",
        [],
        |r| r.get(0),
    )?;
    if has_contrarian_signals_table {
        conn.execute_batch(
            "UPDATE securities SET
                contrarian_score = (SELECT score FROM contrarian_signals WHERE contrarian_signals.conid = securities.conid),
                contrarian_bundle = (SELECT bundle FROM contrarian_signals WHERE contrarian_signals.conid = securities.conid),
                contrarian_computed_at = (SELECT computed_at FROM contrarian_signals WHERE contrarian_signals.conid = securities.conid);
             DROP TABLE contrarian_signals;",
        )?;
    }
    let has_opportunities_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'opportunities'",
        [],
        |r| r.get(0),
    )?;
    if has_opportunities_table {
        conn.execute_batch(
            "UPDATE securities SET
                opportunity_score = (SELECT score FROM opportunities WHERE opportunities.conid = securities.conid),
                opportunity_reasoning = (SELECT reasoning FROM opportunities WHERE opportunities.conid = securities.conid),
                opportunity_dimensions = (SELECT dimensions FROM opportunities WHERE opportunities.conid = securities.conid),
                opportunity_fetched_at = (SELECT fetched_at FROM opportunities WHERE opportunities.conid = securities.conid);
             DROP TABLE opportunities;",
        )?;
    }
    let has_positions_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'positions'",
        [],
        |r| r.get(0),
    )?;
    if has_positions_table {
        conn.execute_batch(
            "UPDATE securities SET
                position_quantity = (SELECT quantity FROM positions WHERE positions.conid = securities.conid),
                position_average_cost = (SELECT average_cost FROM positions WHERE positions.conid = securities.conid),
                position_market_price = (SELECT market_price FROM positions WHERE positions.conid = securities.conid),
                position_currency = (SELECT currency FROM positions WHERE positions.conid = securities.conid),
                position_market_value = (SELECT market_value FROM positions WHERE positions.conid = securities.conid),
                position_unrealized_pnl = (SELECT unrealized_pnl FROM positions WHERE positions.conid = securities.conid),
                position_realized_pnl = (SELECT realized_pnl FROM positions WHERE positions.conid = securities.conid),
                position_synced_at = (SELECT synced_at FROM positions WHERE positions.conid = securities.conid);
             DROP TABLE positions;",
        )?;
    }
    let has_prices_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'prices'",
        [],
        |r| r.get(0),
    )?;
    if has_prices_table {
        conn.execute_batch(
            "UPDATE securities SET
                price_value = (SELECT price FROM prices WHERE prices.conid = securities.conid),
                price_currency = (SELECT currency FROM prices WHERE prices.conid = securities.conid),
                price_fetched_at = (SELECT fetched_at FROM prices WHERE prices.conid = securities.conid);
             DROP TABLE prices;",
        )?;
    }
    let has_timings_table: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'timings'",
        [],
        |r| r.get(0),
    )?;
    if has_timings_table {
        conn.execute_batch(
            "UPDATE securities SET
                timing_score = (SELECT score FROM timings WHERE timings.conid = securities.conid),
                timing_reasoning = (SELECT reasoning FROM timings WHERE timings.conid = securities.conid),
                timing_as_of = (SELECT as_of FROM timings WHERE timings.conid = securities.conid);
             DROP TABLE timings;",
        )?;
    }
    Ok(())
}

pub fn effective_step(d: &SecurityDetails) -> f64 {
    let mut step = d.suggested_size_increment.unwrap_or(1.0);
    if let Some(hard) = d.size_increment {
        step = step.max(hard);
    }
    step
}

const INTERVAL: Duration = Duration::from_secs(30 * 60);

const CLIENT_ID: i32 = 108;

pub fn upsert(conn: &mut Connection, rows: &[SecurityDetails]) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    let n = upsert_in_tx(&tx, rows)?;
    tx.commit()?;
    Ok(n)
}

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

pub fn load_all(conn: &Connection) -> rusqlite::Result<Vec<SecurityDetails>> {
    let mut stmt = conn.prepare(
        "SELECT conid, symbol, isin, cusip, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id,
                size_increment, suggested_size_increment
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
            exchange: row.get(10)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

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
                let broker = IbkrBroker::connect(&addr, CLIENT_ID).await?;
                let details = broker.security_details().await?;

                let mut conn = Connection::open(&db_path)?;
                ensure(&conn)?;
                let n = upsert(&mut conn, &details)?;
                let mut refreshed = 0usize;
                let smart_conids: Vec<i64> = {
                    let mut stmt =
                        conn.prepare("SELECT conid FROM securities WHERE exchange = 'SMART'")?;
                    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
                    rows.collect::<Result<Vec<_>, _>>()?
                };
                for conid in smart_conids {
                    match broker.lookup_security(conid as i32).await {
                        Ok(d) if d.exchange != "SMART" => {
                            upsert(&mut conn, &[d])?;
                            refreshed += 1;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            eprintln!(
                                "securities_sync: venue refresh failed for conid {conid}: {e}"
                            )
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                println!(
                    "securities_sync: upserted {n} securities into {db_path}, refreshed venue of {refreshed} SMART rows"
                );
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
mod manual_bias_tests {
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
    fn nudges_accumulate_and_load() {
        let conn = conn_with_one_security();
        let first = nudge_manual_bias(&conn, 1, 1.0, 100).unwrap().unwrap();
        assert_eq!(first.value, 1.0);
        assert_eq!(first.updated_at, 100);
        let second = nudge_manual_bias(&conn, 1, 1.0, 200).unwrap().unwrap();
        assert_eq!(second.value, 2.0);
        assert_eq!(second.updated_at, 200);
        let loaded = load_manual_biases(&conn).unwrap();
        assert_eq!(loaded.get(&1), Some(&second));
    }

    #[test]
    fn unknown_conid_is_refused_not_stored() {
        let conn = conn_with_one_security();
        assert!(nudge_manual_bias(&conn, 999, 1.0, 100).unwrap().is_none());
        assert!(load_manual_biases(&conn).unwrap().is_empty());
    }

    #[test]
    fn a_manual_sell_fill_consumes_one_queued_trim() {
        let conn = conn_with_one_security();
        nudge_manual_bias(&conn, 1, -2.0, 100).unwrap();
        consume_manual_sell(&conn, 1, 200).unwrap();
        assert_eq!(
            load_manual_biases(&conn).unwrap().get(&1).unwrap().value,
            -1.0
        );
        consume_manual_sell(&conn, 1, 300).unwrap();
        assert!(load_manual_biases(&conn).unwrap().is_empty());
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    fn conn_with_two_securities() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure(&conn).unwrap();
        for (conid, symbol) in [(1, "ACME"), (2, "BIND")] {
            conn.execute(
                "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                    category, subcategory, stock_type, exchange, currency, time_zone_id)
                 VALUES (?1, ?2, 'XX0000000000', 'Test Oyj', 'STK', 'Tech', 'Software', '',
                    'COMMON', 'HEX', 'EUR', 'EET')",
                params![conid, symbol],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn marking_and_loading_exits() {
        let conn = conn_with_two_securities();
        assert!(mark_exiting(&conn, 1).unwrap());
        assert!(!mark_exiting(&conn, 999).unwrap());
        assert_eq!(load_exiting(&conn).unwrap(), vec![1]);
    }

    #[test]
    fn pending_exits_only_see_held_sellable_positions() {
        let conn = conn_with_two_securities();
        conn.execute(
            "UPDATE securities SET position_quantity = 10.0 WHERE conid = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE securities SET position_quantity = 5.0, allow_sell = 0 WHERE conid = 2",
            [],
        )
        .unwrap();
        mark_exiting(&conn, 1).unwrap();
        mark_exiting(&conn, 2).unwrap();
        let exits = pending_exits(&conn).unwrap();
        assert_eq!(exits.len(), 2);
        assert_eq!(
            exits[0],
            PendingExit {
                conid: 1,
                quantity: 10.0,
                allow_sell: true
            }
        );
        assert_eq!(
            exits[1],
            PendingExit {
                conid: 2,
                quantity: 5.0,
                allow_sell: false
            }
        );
        conn.execute(
            "UPDATE securities SET position_quantity = 0 WHERE conid = 1",
            [],
        )
        .unwrap();
        assert_eq!(pending_exits(&conn).unwrap().len(), 1);
    }

    #[test]
    fn remove_security_deletes_every_live_row() {
        let mut conn = conn_with_two_securities();
        crate::watchlist::add(
            &mut conn,
            &crate::broker::SecurityDetails {
                conid: 1,
                symbol: "ACME".into(),
                isin: "XX0000000000".into(),
                cusip: None,
                long_name: "Test Oyj".into(),
                security_type: "STK".into(),
                industry: "Tech".into(),
                category: "Software".into(),
                subcategory: "".into(),
                stock_type: "COMMON".into(),
                exchange: "HEX".into(),
                currency: "EUR".into(),
                time_zone_id: "EET".into(),
                size_increment: None,
                suggested_size_increment: None,
            },
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TABLE planner_plan (conid INTEGER);
             CREATE TABLE planner_sells (conid INTEGER);
             CREATE TABLE position_state (conid INTEGER);
             CREATE TABLE prices (conid INTEGER);
             INSERT INTO planner_plan VALUES (1);
             INSERT INTO planner_sells VALUES (1);
             INSERT INTO position_state VALUES (1);
             INSERT INTO prices VALUES (1);",
        )
        .unwrap();
        assert!(remove_security(&conn, 1).unwrap());
        for table in [
            "securities",
            "watchlist",
            "planner_plan",
            "planner_sells",
            "position_state",
            "prices",
        ] {
            let n: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE conid = 1"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "{table} still holds conid 1");
        }
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM securities WHERE conid = 2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
        assert!(!remove_security(&conn, 999).unwrap());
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
    fn override_is_stored_separately_and_never_changes_identity() {
        let conn = conn_with_one_security();
        assert_eq!(load_all(&conn).unwrap()[0].exchange, "HEX");
        assert!(set_venue_override(&conn, 1, Some("GETTEX")).unwrap());
        assert_eq!(
            load_all(&conn).unwrap()[0].exchange,
            "HEX",
            "load_all always returns the primary venue; the override is reads-only"
        );
        let stored: Option<String> = conn
            .query_row(
                "SELECT venue_override FROM securities WHERE conid = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored.as_deref(), Some("GETTEX"));
        assert!(set_venue_override(&conn, 1, None).unwrap());
        let cleared: Option<String> = conn
            .query_row(
                "SELECT venue_override FROM securities WHERE conid = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cleared, None);
    }

    #[test]
    fn venue_override_unknown_conid_refused() {
        let conn = conn_with_one_security();
        assert!(!set_venue_override(&conn, 42, Some("GETTEX")).unwrap());
    }
}
