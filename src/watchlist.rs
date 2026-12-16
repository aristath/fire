//! The `watchlist` table — the curated half of fire's universe.
//!
//! Holdings arrive from the broker; the watchlist is what a human chose to
//! follow *before* owning it. One row per conid. The reference data for a
//! watchlist entry lives in `securities` like any other security's, written in
//! the same transaction as the watchlist row, so the two tables never disagree
//! about what fire knows.
//!
//! Curation is the one interaction the strategy leaves to the human, so this
//! table is fire's home for it: the web UI adds through [`add`], and anything
//! that needs the universe reads holdings ∪ watchlist.

use rusqlite::{params, Connection};

use crate::broker::SecurityDetails;
use crate::securities;

/// The `watchlist` schema: one row per curated conid.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS watchlist (
    conid    INTEGER PRIMARY KEY,
    added_at INTEGER NOT NULL
);";

/// Add `details` to the watchlist, persisting its reference data in the same
/// transaction. Returns `false` when the conid was already listed (nothing
/// changes); `true` when this call added it.
pub fn add(conn: &mut Connection, details: &SecurityDetails) -> rusqlite::Result<bool> {
    conn.execute_batch(SCHEMA)?;
    let tx = conn.transaction()?;
    let changed = tx.execute(
        "INSERT OR IGNORE INTO watchlist (conid, added_at) VALUES (?1, ?2)",
        params![details.conid, now()],
    )?;
    if changed == 0 {
        // Already curated — leave everything untouched, including added_at.
        tx.rollback()?;
        return Ok(false);
    }
    securities::upsert_in_tx(&tx, std::slice::from_ref(details))?;
    tx.commit()?;
    Ok(true)
}

/// Every conid on the watchlist, ordered — the UI's already-added state.
/// An absent table (fresh database, nothing curated yet) reads as empty
/// rather than an error: a GET must never need write access to answer.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<i32>> {
    match conn.query_row(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'watchlist'",
        [],
        |row| row.get::<_, String>(0),
    ) {
        Ok(_) => {} // table exists
        // No rows means the table is absent — not an error, just nothing
        // curated yet.
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let mut stmt = conn.prepare("SELECT conid FROM watchlist ORDER BY conid")?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    rows.collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fictional reference data — same spirit as the securities tests.
    fn fictional(conid: i32) -> SecurityDetails {
        SecurityDetails {
            conid,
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
        }
    }

    #[test]
    fn add_writes_watchlist_and_reference_together() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(securities::SCHEMA).unwrap();

        assert!(add(&mut conn, &fictional(424242)).unwrap());
        assert_eq!(list(&conn).unwrap(), vec![424242]);
        // The reference data landed in `securities` in the same transaction.
        let loaded = securities::load_all(&conn).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].conid, 424242);
    }

    #[test]
    fn re_add_is_a_noop() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(securities::SCHEMA).unwrap();

        assert!(add(&mut conn, &fictional(424242)).unwrap());
        assert!(!add(&mut conn, &fictional(424242)).unwrap());
        assert_eq!(list(&conn).unwrap(), vec![424242]);
    }

    #[test]
    fn list_on_missing_table_is_empty() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(list(&conn).unwrap().is_empty());
    }
}
