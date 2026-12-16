//! The `opportunities` table — the current opportunity judgment per security.
//!
//! The price pipeline answers "what is it worth today". This table answers
//! the other question: "is NOW a good time to buy, or is it too high?" — a
//! perishable, timing-sensitive judgment an agent session reasons about from
//! online sources, not arithmetic over indicators. One row per security
//! (current state, upsert): the score, the full dimension breakdown behind
//! it, the prose reasoning, and the moment fire learned it. A score without
//! its timestamp is not a score.

use rusqlite::{params, Connection};

/// The `opportunities` schema: one row per security, the judgment and its
/// moment.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS opportunities (
    conid      INTEGER PRIMARY KEY,
    score      REAL    NOT NULL,
    reasoning  TEXT    NOT NULL,
    dimensions TEXT    NOT NULL,
    fetched_at INTEGER NOT NULL
);",
    )
}

/// The dimensions every score is broken into, fixed so that a score means the
/// same thing across securities. Each is judged 0..1 by the session; the
/// overall score is the session's weighted synthesis of them.
pub const DIMENSIONS: [&str; 6] = [
    "fair_value",
    "peers",
    "own_history",
    "fundamental_momentum",
    "tailwind",
    "entry_timing",
];

/// Why a judgment write was refused, in words the calling agent can act on.
#[derive(Debug, PartialEq)]
pub enum OpportunityError {
    /// Fire does not know this conid — it is not in the `securities` table.
    UnknownSecurity(i32),
    /// Not a usable score: outside 0..=1, or not a finite number.
    BadScore(f64),
    /// The prose reasoning was empty — a score without a why is not auditable.
    EmptyReasoning,
    /// The dimension breakdown is missing, incomplete, or malformed.
    BadDimensions(String),
    /// The database itself refused the write.
    Storage(String),
}

impl std::fmt::Display for OpportunityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpportunityError::UnknownSecurity(c) => {
                write!(f, "unknown conid {c}: not in the securities table")
            }
            OpportunityError::BadScore(s) => {
                write!(f, "{s} is not a score: must be a finite number in [0, 1]")
            }
            OpportunityError::EmptyReasoning => {
                write!(f, "reasoning is empty: every score needs a why")
            }
            OpportunityError::BadDimensions(m) => {
                write!(f, "bad dimensions: {m}")
            }
            OpportunityError::Storage(m) => write!(f, "storage error: {m}"),
        }
    }
}

impl std::error::Error for OpportunityError {}

/// Check the dimension breakdown: an object carrying every fixed dimension,
/// each an object with a score in 0..=1 and a non-empty one-line reasoning.
fn validate_dimensions(dimensions: &serde_json::Value) -> Result<(), String> {
    let object = dimensions.as_object().ok_or_else(|| {
        "dimensions must be an object mapping dimension names to {\"score\", \"reasoning\"}"
            .to_string()
    })?;
    for name in DIMENSIONS {
        let entry = object
            .get(name)
            .ok_or_else(|| format!("dimensions is missing '{name}'"))?;
        let score = entry
            .get("score")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| format!("dimension '{name}' needs a numeric score"))?;
        if !score.is_finite() || !(0.0..=1.0).contains(&score) {
            return Err(format!(
                "dimension '{name}' has score {score}, outside [0, 1]"
            ));
        }
        let why = entry
            .get("reasoning")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("dimension '{name}' needs a non-empty reasoning"))?;
        let _ = why;
    }
    Ok(())
}

/// Store one opportunity judgment for `conid`, stamped now; a prior row for
/// the same conid is replaced. Returns the timestamp stored.
///
/// Validation is the write door: an unknown conid, a score outside 0..=1, an
/// empty reasoning, or an incomplete dimension breakdown is refused before
/// anything lands, so a bad agent call changes nothing and the pipeline's
/// next trigger retries.
pub fn store_opportunity(
    conn: &mut Connection,
    conid: i32,
    score: f64,
    reasoning: &str,
    dimensions: &serde_json::Value,
) -> Result<i64, OpportunityError> {
    if !score.is_finite() || !(0.0..=1.0).contains(&score) {
        return Err(OpportunityError::BadScore(score));
    }
    if reasoning.trim().is_empty() {
        return Err(OpportunityError::EmptyReasoning);
    }
    validate_dimensions(dimensions).map_err(OpportunityError::BadDimensions)?;
    ensure_schema(conn).map_err(|e| OpportunityError::Storage(e.to_string()))?;
    let _: String = conn
        .query_row(
            "SELECT currency FROM securities WHERE conid = ?1",
            params![conid],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => OpportunityError::UnknownSecurity(conid),
            other => OpportunityError::Storage(other.to_string()),
        })?;
    let stored_dimensions =
        serde_json::to_string(dimensions).map_err(|e| OpportunityError::Storage(e.to_string()))?;
    let now = now_secs();
    conn.execute(
        "INSERT INTO opportunities (conid, score, reasoning, dimensions, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conid) DO UPDATE SET
            score      = excluded.score,
            reasoning  = excluded.reasoning,
            dimensions = excluded.dimensions,
            fetched_at = excluded.fetched_at",
        params![conid, score, reasoning.trim(), stored_dimensions, now],
    )
    .map_err(|e| OpportunityError::Storage(e.to_string()))?;
    Ok(now)
}

/// One stored judgment, as the pipeline and the UI read it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredOpportunity {
    pub conid: i32,
    pub score: f64,
    pub reasoning: String,
    pub dimensions: serde_json::Value,
    pub fetched_at: i64,
}

/// Every stored judgment. A plain read — no schema creation — so a read-only
/// connection against a database without the table yet simply errors and the
/// caller degrades to "no judgments stored".
pub fn load_opportunities(conn: &Connection) -> rusqlite::Result<Vec<StoredOpportunity>> {
    let mut stmt = conn.prepare(
        "SELECT conid, score, reasoning, dimensions, fetched_at FROM opportunities ORDER BY conid",
    )?;
    let rows = stmt.query_map([], |row| {
        let dimensions_text: String = row.get(3)?;
        Ok(StoredOpportunity {
            conid: row.get(0)?,
            score: row.get(1)?,
            reasoning: row.get(2)?,
            // Rows are validated at the write door; unparseable content
            // surfaces as null rather than killing the whole read.
            dimensions: serde_json::from_str(&dimensions_text).unwrap_or(serde_json::Value::Null),
            fetched_at: row.get(4)?,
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
    use serde_json::json;

    /// A fresh database per test: tests run in parallel and must not share
    /// (or delete each other's) files.
    fn fictional_db(name: &str) -> (Connection, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("fire-opportunities-{name}.sqlite"));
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

    fn good_dimensions() -> serde_json::Value {
        let mut object = serde_json::Map::new();
        for name in DIMENSIONS {
            object.insert(
                name.to_string(),
                json!({"score": 0.6, "reasoning": "a reason, in one line"}),
            );
        }
        serde_json::Value::Object(object)
    }

    #[test]
    fn store_then_load_round_trips() {
        let (mut conn, path) = fictional_db("round-trip");
        let ts = store_opportunity(
            &mut conn,
            424242,
            0.65,
            "modestly undervalued",
            &good_dimensions(),
        )
        .unwrap();
        assert!(ts > 0);

        let rows = load_opportunities(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conid, 424242);
        assert_eq!(rows[0].score, 0.65);
        assert_eq!(rows[0].reasoning, "modestly undervalued");
        assert_eq!(rows[0].dimensions, good_dimensions());
        assert_eq!(rows[0].fetched_at, ts);

        // A second store replaces, never duplicates.
        store_opportunity(&mut conn, 424242, 0.7, "better now", &good_dimensions()).unwrap();
        let rows = load_opportunities(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].score, 0.7);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn bad_writes_are_refused_at_the_door() {
        let (mut conn, path) = fictional_db("refusals");

        assert_eq!(
            store_opportunity(&mut conn, 999999, 0.5, "why", &good_dimensions()),
            Err(OpportunityError::UnknownSecurity(999999))
        );
        assert!(matches!(
            store_opportunity(&mut conn, 424242, 1.5, "why", &good_dimensions()),
            Err(OpportunityError::BadScore(_))
        ));
        assert!(matches!(
            store_opportunity(&mut conn, 424242, f64::NAN, "why", &good_dimensions()),
            Err(OpportunityError::BadScore(_))
        ));
        assert_eq!(
            store_opportunity(&mut conn, 424242, 0.5, "   ", &good_dimensions()),
            Err(OpportunityError::EmptyReasoning)
        );
        // A missing dimension, and a dimension with an out-of-range score.
        let missing = json!({"fair_value": {"score": 0.5, "reasoning": "x"}});
        assert!(matches!(
            store_opportunity(&mut conn, 424242, 0.5, "why", &missing),
            Err(OpportunityError::BadDimensions(_))
        ));
        let mut hot = good_dimensions();
        hot["peers"]["score"] = json!(1.4);
        assert!(matches!(
            store_opportunity(&mut conn, 424242, 0.5, "why", &hot),
            Err(OpportunityError::BadDimensions(_))
        ));
        // Nothing landed despite the refusals.
        assert_eq!(load_opportunities(&conn).unwrap().len(), 0);
        std::fs::remove_file(path).ok();
    }
}
