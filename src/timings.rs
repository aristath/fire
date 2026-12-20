use rusqlite::{params, Connection};

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS timings (
    conid     INTEGER PRIMARY KEY,
    score     REAL    NOT NULL,
    reasoning TEXT    NOT NULL,
    as_of     INTEGER NOT NULL
);",
    )
}

pub fn band_of(score: f64) -> &'static str {
    if score < 0.2 {
        "strong sell"
    } else if score < 0.4 {
        "sell"
    } else if score <= 0.6 {
        "hold"
    } else if score <= 0.8 {
        "buy"
    } else {
        "strong buy"
    }
}

#[derive(Debug, PartialEq)]
pub enum TimingError {
    UnknownSecurity(i32),
    BadScore(f64),
    EmptyReasoning,
    Storage(String),
}

impl std::fmt::Display for TimingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TimingError::UnknownSecurity(c) => {
                write!(f, "unknown conid {c}: not in the securities table")
            }
            TimingError::BadScore(s) => {
                write!(f, "{s} is not a score: must be a finite number in [0, 1]")
            }
            TimingError::EmptyReasoning => {
                write!(f, "reasoning is empty: every score needs a why")
            }
            TimingError::Storage(m) => write!(f, "storage error: {m}"),
        }
    }
}

impl std::error::Error for TimingError {}

pub fn store_timing(
    conn: &mut Connection,
    conid: i32,
    score: f64,
    reasoning: &str,
) -> Result<i64, TimingError> {
    if !score.is_finite() || !(0.0..=1.0).contains(&score) {
        return Err(TimingError::BadScore(score));
    }
    if reasoning.trim().is_empty() {
        return Err(TimingError::EmptyReasoning);
    }
    ensure_schema(conn).map_err(|e| TimingError::Storage(e.to_string()))?;
    let _: String = conn
        .query_row(
            "SELECT currency FROM securities WHERE conid = ?1",
            params![conid],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => TimingError::UnknownSecurity(conid),
            other => TimingError::Storage(other.to_string()),
        })?;
    let now = now_secs();
    conn.execute(
        "INSERT INTO timings (conid, score, reasoning, as_of)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(conid) DO UPDATE SET
            score     = excluded.score,
            reasoning = excluded.reasoning,
            as_of     = excluded.as_of",
        params![conid, score, reasoning.trim(), now],
    )
    .map_err(|e| TimingError::Storage(e.to_string()))?;
    Ok(now)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredTiming {
    pub conid: i32,
    pub score: f64,
    pub reasoning: String,
    pub as_of: i64,
}

pub fn load_timings(conn: &Connection) -> rusqlite::Result<Vec<StoredTiming>> {
    let mut stmt =
        conn.prepare("SELECT conid, score, reasoning, as_of FROM timings ORDER BY conid")?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredTiming {
            conid: row.get(0)?,
            score: row.get(1)?,
            reasoning: row.get(2)?,
            as_of: row.get(3)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fictional(conid: i32) -> crate::broker::SecurityDetails {
        crate::broker::SecurityDetails {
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
    fn store_then_load_round_trips() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(424242)]).unwrap();

        let ts = store_timing(
            &mut conn,
            424242,
            0.65,
            "The washout passed; the moment is favorable.",
        )
        .unwrap();
        assert!(ts > 0);
        store_timing(&mut conn, 424242, 0.3, "Revised: the bounce failed.").unwrap();
        let rows = load_timings(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conid, 424242);
        assert_eq!(rows[0].score, 0.3);
        assert_eq!(rows[0].reasoning, "Revised: the bounce failed.");
        assert!(rows[0].as_of >= ts, "the replacement is never older");
    }

    #[test]
    fn refusals_are_explicit() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(424242)]).unwrap();

        assert_eq!(
            store_timing(&mut conn, 424242, 1.5, "x").unwrap_err(),
            TimingError::BadScore(1.5)
        );
        assert!(matches!(
            store_timing(&mut conn, 424242, f64::NAN, "x").unwrap_err(),
            TimingError::BadScore(_)
        ));
        assert_eq!(
            store_timing(&mut conn, 424242, 0.5, "   ").unwrap_err(),
            TimingError::EmptyReasoning
        );
        assert_eq!(
            store_timing(&mut conn, 999, 0.5, "unknown name").unwrap_err(),
            TimingError::UnknownSecurity(999)
        );
        assert!(load_timings(&conn).unwrap().is_empty());
    }

    #[test]
    fn bands_are_five_and_hold_is_neutral() {
        assert_eq!(band_of(0.0), "strong sell");
        assert_eq!(band_of(0.19), "strong sell");
        assert_eq!(band_of(0.2), "sell");
        assert_eq!(band_of(0.39), "sell");
        assert_eq!(band_of(0.4), "hold");
        assert_eq!(band_of(0.5), "hold");
        assert_eq!(band_of(0.6), "hold");
        assert_eq!(band_of(0.61), "buy");
        assert_eq!(band_of(0.8), "buy");
        assert_eq!(band_of(0.81), "strong buy");
        assert_eq!(band_of(1.0), "strong buy");
    }
}
