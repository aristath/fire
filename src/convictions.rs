use rusqlite::{params, Connection};

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS convictions (
    conid      INTEGER PRIMARY KEY,
    score      REAL    NOT NULL,
    rationale  TEXT    NOT NULL,
    updated_at INTEGER NOT NULL,
    ideal_weight REAL
);",
    )?;
    if let Err(e) = conn.execute_batch("ALTER TABLE convictions ADD COLUMN ideal_weight REAL") {
        if !e.to_string().contains("duplicate column name") {
            return Err(e);
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum ConvictionError {
    UnknownSecurity(i32),
    BadScore(f64),
    EmptyRationale,
    Storage(String),
}

impl std::fmt::Display for ConvictionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvictionError::UnknownSecurity(c) => {
                write!(f, "unknown conid {c}: not in the securities table")
            }
            ConvictionError::BadScore(s) => {
                write!(f, "{s} is not a score: must be a finite number in [0, 1]")
            }
            ConvictionError::EmptyRationale => {
                write!(f, "rationale is empty: every conviction needs a why")
            }
            ConvictionError::Storage(m) => write!(f, "storage error: {m}"),
        }
    }
}

impl std::error::Error for ConvictionError {}

pub fn store_conviction(
    conn: &mut Connection,
    conid: i32,
    score: f64,
    rationale: &str,
) -> Result<i64, ConvictionError> {
    if !score.is_finite() || !(0.0..=1.0).contains(&score) {
        return Err(ConvictionError::BadScore(score));
    }
    if rationale.trim().is_empty() {
        return Err(ConvictionError::EmptyRationale);
    }
    ensure_schema(conn).map_err(|e| ConvictionError::Storage(e.to_string()))?;
    let _: String = conn
        .query_row(
            "SELECT symbol FROM securities WHERE conid = ?1",
            params![conid],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ConvictionError::UnknownSecurity(conid),
            other => ConvictionError::Storage(other.to_string()),
        })?;
    let now = now_secs();
    conn.execute(
        "INSERT INTO convictions (conid, score, rationale, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(conid) DO UPDATE SET
            score      = excluded.score,
            rationale  = excluded.rationale,
            updated_at = excluded.updated_at",
        params![conid, score, rationale.trim(), now],
    )
    .map_err(|e| ConvictionError::Storage(e.to_string()))?;
    crate::ideal::refresh(conn).map_err(|e| ConvictionError::Storage(e.to_string()))?;
    Ok(now)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredConviction {
    pub conid: i32,
    pub score: f64,
    pub rationale: String,
    pub updated_at: i64,
    pub ideal_weight: Option<f64>,
}

pub fn load_convictions(conn: &Connection) -> rusqlite::Result<Vec<StoredConviction>> {
    let mut stmt = conn.prepare(
        "SELECT conid, score, rationale, updated_at, ideal_weight FROM convictions ORDER BY conid",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredConviction {
            conid: row.get(0)?,
            score: row.get(1)?,
            rationale: row.get(2)?,
            updated_at: row.get(3)?,
            ideal_weight: row.get(4)?,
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

    fn fictional_db(name: &str) -> (Connection, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("fire-convictions-{name}.sqlite"));
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        ensure_schema(&conn).unwrap();
        let fictional = crate::broker::SecurityDetails {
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
        };
        crate::securities::upsert(&mut conn, &[fictional]).unwrap();
        (conn, path)
    }

    #[test]
    fn store_then_load_round_trips() {
        let (mut conn, path) = fictional_db("round-trip");
        let ts = store_conviction(&mut conn, 424242, 0.75, "structural tailwind").unwrap();
        assert!(ts > 0);

        let rows = load_convictions(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conid, 424242);
        assert_eq!(rows[0].score, 0.75);
        assert_eq!(rows[0].rationale, "structural tailwind");
        assert_eq!(rows[0].updated_at, ts);

        store_conviction(&mut conn, 424242, 0.8, "better now").unwrap();
        let rows = load_convictions(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].score, 0.8);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bad_writes_are_refused_at_the_door() {
        let (mut conn, path) = fictional_db("refusals");

        assert_eq!(
            store_conviction(&mut conn, 999999, 0.5, "why"),
            Err(ConvictionError::UnknownSecurity(999999))
        );
        assert!(matches!(
            store_conviction(&mut conn, 424242, 1.5, "why"),
            Err(ConvictionError::BadScore(_))
        ));
        assert!(matches!(
            store_conviction(&mut conn, 424242, f64::NAN, "why"),
            Err(ConvictionError::BadScore(_))
        ));
        assert_eq!(
            store_conviction(&mut conn, 424242, 0.5, "   "),
            Err(ConvictionError::EmptyRationale)
        );
        assert_eq!(load_convictions(&conn).unwrap().len(), 0);
        std::fs::remove_file(path).ok();
    }
}
