//! The web UI server.
//!
//! A tiny Axum app with two routes:
//!
//! - `GET /`                the Alpine.js page (embedded at compile time, so
//!   the binary has no runtime file dependencies)
//! - `GET /api/securities`  everything fire knows about its holdings, as JSON
//!
//! The API joins two sources: *reference data* from the `securities` table
//! (kept current by `securities_sync`) and the *live position picture* from the
//! broker (quantity, cost, market value, P&L). Each request opens its own
//! broker connection, so the API self-heals after gateway restarts; if the
//! broker is unreachable the reference data is still served, with the live
//! fields null and an explanation in `live_error`. Monetary values are all
//! converted to [`DISPLAY_CURRENCY`] server-side from the `fx_rates` table;
//! if a rate is missing, the affected fields are null and `rates_error`
//! explains, rather than a wrong number reaching the screen.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Html;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use tokio::net::TcpListener;

use crate::broker::{Broker, IbkrBroker};
use crate::fx;
use crate::securities;

/// The single-page UI, embedded at compile time.
const INDEX_HTML: &str = include_str!("../web/index.html");

/// Client ids for the API's per-request broker connections, round-robined so
/// concurrent requests never collide. 100 is ibg-controller, 101 the app,
/// 102-108 probes and jobs; this range is the web UI's.
const CLIENT_ID_BASE: i32 = 110;
const CLIENT_ID_SLOTS: usize = 10;

/// The currency every monetary value in the API is expressed in: the account's
/// base, and the one currency fire plans and displays in.
const DISPLAY_CURRENCY: &str = "EUR";

/// Convert a monetary amount from the position's currency into the display
/// currency using the stored rates. `None` when no rate exists for the pair —
/// the UI shows a dash rather than a wrong number.
fn to_eur(value: f64, currency: &str, rates: &HashMap<(String, String), f64>) -> Option<f64> {
    if currency == DISPLAY_CURRENCY {
        return Some(value);
    }
    rates
        .get(&(currency.to_string(), DISPLAY_CURRENCY.to_string()))
        .map(|rate| value * rate)
}

#[derive(Clone)]
struct AppState {
    db_path: String,
    broker_addr: String,
    next_slot: Arc<AtomicUsize>,
}

/// One row of the UI table: what the table displays, plus the conid used as
/// the list key. Everything else fire knows about a security stays in the
/// database and the broker seam until a feature actually needs it here.
#[derive(Serialize)]
struct UiRow {
    /// Stable list key.
    conid: i32,
    symbol: String,
    long_name: String,
    // Live position data (broker); null when the broker is unreachable or no
    // FX rate exists for the position's currency. Monetary fields are all in
    // `DISPLAY_CURRENCY`, converted server-side.
    quantity: Option<f64>,
    average_cost: Option<f64>,
    market_price: Option<f64>,
    market_value: Option<f64>,
    unrealized_pnl: Option<f64>,
}

#[derive(Serialize)]
struct SecuritiesResponse {
    rows: Vec<UiRow>,
    /// Set when live position data could not be fetched; the reference data is
    /// still served from the database.
    live_error: Option<String>,
    /// Set when a position's currency has no stored FX rate, so its monetary
    /// fields could not be converted to the display currency.
    rates_error: Option<String>,
}

/// Serve the UI until the process exits.
pub async fn serve(listener: TcpListener, db_path: String, broker_addr: String) {
    let state = AppState {
        db_path,
        broker_addr,
        next_slot: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/api/securities", get(securities_api))
        .with_state(state);
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("web: server error: {e}");
    }
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn securities_api(State(state): State<AppState>) -> Json<SecuritiesResponse> {
    // Reference data and FX rates from the database, opened read-only so a GET
    // can never create or modify files. A missing or unreadable DB yields no
    // rows; the sync jobs create and fill the tables within seconds of
    // startup.
    let (reference, rates, mut rates_error) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let reference = securities::load_all(&conn).unwrap_or_else(|e| {
                    eprintln!("web: could not load securities table: {e}");
                    Vec::new()
                });
                match fx::load_rates(&conn) {
                    Ok(rates) => (reference, rates, None),
                    Err(e) => {
                        eprintln!("web: could not load fx_rates table: {e}");
                        (
                            reference,
                            HashMap::new(),
                            Some(format!("fx rates unavailable: {e}")),
                        )
                    }
                }
            }
            Err(e) => {
                eprintln!("web: could not open database: {e}");
                (Vec::new(), HashMap::new(), None)
            }
        };

    // Live position picture: a fresh broker connection per request, on a
    // round-robin client id so concurrent requests do not collide.
    let slot = state.next_slot.fetch_add(1, Ordering::Relaxed) % CLIENT_ID_SLOTS;
    let client_id = CLIENT_ID_BASE + slot as i32;
    let (live, live_error) = match IbkrBroker::connect(&state.broker_addr, client_id).await {
        Ok(broker) => match broker.holdings().await {
            Ok(holdings) => (Some(holdings), None),
            Err(e) => (None, Some(e.to_string())),
        },
        Err(e) => (None, Some(e.to_string())),
    };

    // Currencies held but missing a stored rate: the UI banner explains that
    // those rows could not be converted, instead of showing wrong numbers.
    if rates_error.is_none() {
        let mut missing: Vec<&str> = reference
            .iter()
            .map(|d| d.currency.as_str())
            .filter(|c| *c != DISPLAY_CURRENCY)
            .filter(|c| !rates.contains_key(&((*c).to_string(), DISPLAY_CURRENCY.to_string())))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            rates_error = Some(format!(
                "no stored FX rate for {} -> {DISPLAY_CURRENCY}",
                missing.join(", ")
            ));
        }
    }

    let rows = reference
        .into_iter()
        .map(|d| {
            let pos = live.as_ref().and_then(|holdings| {
                holdings
                    .iter()
                    .find(|p| p.security.symbol == d.symbol && p.security.exchange == d.exchange)
            });
            UiRow {
                conid: d.conid,
                symbol: d.symbol,
                long_name: d.long_name,
                quantity: pos.map(|p| p.quantity),
                average_cost: pos.and_then(|p| to_eur(p.average_cost, &d.currency, &rates)),
                market_price: pos.and_then(|p| to_eur(p.market_price, &d.currency, &rates)),
                market_value: pos.and_then(|p| to_eur(p.market_value, &d.currency, &rates)),
                unrealized_pnl: pos.and_then(|p| to_eur(p.unrealized_pnl, &d.currency, &rates)),
            }
        })
        .collect();

    Json(SecuritiesResponse {
        rows,
        live_error,
        rates_error,
    })
}
