//! The `prices` table — the current market price of each security, stamped
//! with the moment fire learned it.
//!
//! Holdings are priced for free by the broker's position feed. The rest of the
//! universe is not: IBKR gates market data by subscription, not by ownership,
//! and this account holds no equity subscriptions. Prices for those names come
//! from a pipeline — an agent session finds the price online and stores it
//! through the `put_price` tool. This table is where that lands: one row per
//! security (current state, upsert — fire cares about now, not about history),
//! stamped with `fetched_at` so every reader knows how old the number is.
//! A price without its timestamp is not a price.

use rusqlite::{params, Connection};

/// The `prices` schema: one row per security, current price and its moment.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS prices (
    conid      INTEGER PRIMARY KEY,
    price      REAL    NOT NULL,
    currency   TEXT    NOT NULL,
    fetched_at INTEGER NOT NULL
);",
    )
}

/// Why a price write was refused, in words the calling agent can act on.
#[derive(Debug, PartialEq)]
pub enum PriceError {
    /// Fire does not know this conid — the caller keyed on a security that is
    /// not in the `securities` table.
    UnknownSecurity(i32),
    /// The price arrived in a currency other than the listing's: the agent
    /// fetched the wrong thing, or converted when it should not have.
    CurrencyMismatch {
        /// What the security actually trades in.
        listing: String,
        /// What the write carried.
        received: String,
    },
    /// Not a usable number (zero, negative, NaN, infinite).
    NotAPrice(f64),
    /// The database itself refused the write.
    Storage(String),
}

impl std::fmt::Display for PriceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PriceError::UnknownSecurity(c) => {
                write!(f, "unknown conid {c}: not in the securities table")
            }
            PriceError::CurrencyMismatch { listing, received } => write!(
                f,
                "currency mismatch: {received} received but the listing trades in {listing}; \
                 report the price in the listing currency, do not convert"
            ),
            PriceError::NotAPrice(p) => write!(f, "{p} is not a price: must be finite and > 0"),
            PriceError::Storage(m) => write!(f, "storage error: {m}"),
        }
    }
}

impl std::error::Error for PriceError {}

/// Store `price` for `conid` in `currency`, stamped now; a prior row for the
/// same conid is replaced. Returns the timestamp stored.
///
/// Validation is the write door: an unknown conid, a currency other than the
/// listing's, or a non-price number is refused before anything lands, so a
/// bad agent call changes nothing and the pipeline's next trigger retries.
pub fn store_price(
    conn: &mut Connection,
    conid: i32,
    price: f64,
    currency: &str,
) -> Result<i64, PriceError> {
    if !price.is_finite() || price <= 0.0 {
        return Err(PriceError::NotAPrice(price));
    }
    ensure_schema(conn).map_err(|e| PriceError::Storage(e.to_string()))?;
    let listing: String = conn
        .query_row(
            "SELECT currency FROM securities WHERE conid = ?1",
            params![conid],
            |row| row.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => PriceError::UnknownSecurity(conid),
            other => PriceError::Storage(other.to_string()),
        })?;
    if listing != currency {
        return Err(PriceError::CurrencyMismatch {
            listing,
            received: currency.to_string(),
        });
    }
    let now = now_secs();
    conn.execute(
        "INSERT INTO prices (conid, price, currency, fetched_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(conid) DO UPDATE SET
            price      = excluded.price,
            currency   = excluded.currency,
            fetched_at = excluded.fetched_at",
        params![conid, price, currency, now],
    )
    .map_err(|e| PriceError::Storage(e.to_string()))?;
    Ok(now)
}

/// One security of fire's universe with its stored price, if any: the shape
/// the universe tools and the price pipeline read.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct UniverseRow {
    pub conid: i32,
    pub symbol: String,
    pub long_name: String,
    pub isin: String,
    pub exchange: String,
    pub currency: String,
    /// The stored price, in [`UniverseRow::price_currency`]; absent when the
    /// pipeline has not priced this security yet.
    pub price: Option<f64>,
    pub price_currency: Option<String>,
    /// Unix seconds when the price was stored; absent with the price.
    pub fetched_at: Option<i64>,
}

/// The whole universe — everything in `securities` (holdings plus watchlist,
/// which share the table) with prices left-joined.
pub fn universe(conn: &Connection) -> rusqlite::Result<Vec<UniverseRow>> {
    ensure_schema(conn)?;
    let mut stmt = conn.prepare(
        "SELECT s.conid, s.symbol, s.long_name, s.isin, COALESCE(s.venue_override, s.exchange), s.currency,
                p.price, p.currency, p.fetched_at
         FROM securities s
         LEFT JOIN prices p ON p.conid = s.conid
         ORDER BY s.symbol",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(UniverseRow {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            long_name: row.get(2)?,
            isin: row.get(3)?,
            exchange: row.get(4)?,
            currency: row.get(5)?,
            price: row.get(6)?,
            price_currency: row.get(7)?,
            fetched_at: row.get(8)?,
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

/// One stored price, as the UI reads it: the number, its currency, and the
/// moment it was learned.
#[derive(Debug, Clone)]
pub struct StoredPrice {
    pub conid: i32,
    pub price: f64,
    pub currency: String,
    pub fetched_at: i64,
}

/// Every stored price. A plain read — no schema creation — so a read-only
/// connection against a database without the table yet simply errors and the
/// caller degrades to "no stored prices".
pub fn load_prices(conn: &Connection) -> rusqlite::Result<Vec<StoredPrice>> {
    let mut stmt =
        conn.prepare("SELECT conid, price, currency, fetched_at FROM prices ORDER BY conid")?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredPrice {
            conid: row.get(0)?,
            price: row.get(1)?,
            currency: row.get(2)?,
            fetched_at: row.get(3)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fictional security, same spirit as the other table tests.
    fn fictional(conid: i32, currency: &str) -> crate::broker::SecurityDetails {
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
            currency: currency.into(),
            time_zone_id: "Europe/Test".into(),
            size_increment: None,
            suggested_size_increment: None,
        }
    }

    #[test]
    fn store_then_universe_round_trips() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(424242, "EUR")]).unwrap();

        let ts = store_price(&mut conn, 424242, 12.5, "EUR").unwrap();
        assert!(ts > 0);

        let rows = universe(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].price, Some(12.5));
        assert_eq!(rows[0].price_currency.as_deref(), Some("EUR"));
        assert_eq!(rows[0].fetched_at, Some(ts));

        // A second store replaces, never duplicates.
        store_price(&mut conn, 424242, 13.0, "EUR").unwrap();
        let rows = universe(&conn).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].price, Some(13.0));
    }

    #[test]
    fn load_prices_returns_stored_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(424242, "EUR")]).unwrap();
        let ts = store_price(&mut conn, 424242, 12.5, "EUR").unwrap();

        let prices = load_prices(&conn).unwrap();
        assert_eq!(prices.len(), 1);
        assert_eq!(prices[0].conid, 424242);
        assert_eq!(prices[0].price, 12.5);
        assert_eq!(prices[0].currency, "EUR");
        assert_eq!(prices[0].fetched_at, ts);
    }

    #[test]
    fn unpriced_security_is_present_with_no_price() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(1, "EUR")]).unwrap();
        let rows = universe(&conn).unwrap();
        assert_eq!(rows[0].price, None);
        assert_eq!(rows[0].fetched_at, None);
    }

    #[test]
    fn bad_writes_are_refused_at_the_door() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(&mut conn, &[fictional(424242, "EUR")]).unwrap();

        assert_eq!(
            store_price(&mut conn, 999999, 1.0, "EUR"),
            Err(PriceError::UnknownSecurity(999999))
        );
        assert_eq!(
            store_price(&mut conn, 424242, 1.0, "USD"),
            Err(PriceError::CurrencyMismatch {
                listing: "EUR".into(),
                received: "USD".into()
            })
        );
        assert!(matches!(
            store_price(&mut conn, 424242, 0.0, "EUR"),
            Err(PriceError::NotAPrice(_))
        ));
        assert!(matches!(
            store_price(&mut conn, 424242, f64::NAN, "EUR"),
            Err(PriceError::NotAPrice(_))
        ));
        // Nothing landed despite the refusals.
        assert_eq!(universe(&conn).unwrap()[0].price, None);
    }
}
