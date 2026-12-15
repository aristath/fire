//! The web UI server.
//!
//! A tiny Axum app with four routes:
//!
//! - `GET /`                 the Alpine.js page (embedded at compile time, so
//!   the binary has no runtime file dependencies)
//! - `GET /api/securities`   everything fire knows about its holdings, as JSON
//! - `GET /api/search?q=`    security search (ticker prefix, company name, or
//!   ISIN) for the add-security modal
//! - `GET/POST /api/watchlist` the curated universe: list conids, or add one
//!   (fetching its full reference data from the broker on the way in)
//!
//! The API joins two sources: *reference data* from the `securities` table
//! (kept current by `securities_sync`) and the *live position picture* from the
//! broker (quantity, cost, market value, P&L). Each request opens its own
//! broker connection, so the API self-heals after gateway restarts; if the
//! broker is unreachable the reference data is still served, with the live
//! fields null and an explanation in `live_error`. Monetary values are all
//! converted to [`DISPLAY_CURRENCY`] server-side from the `fx_rates` table;
//! if a rate is missing, the affected fields are null and `rates_error`
//! explains, rather than a wrong number reaching the screen. Reads open the
//! database read-only; only the watchlist add writes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

use crate::broker::{Broker, IbkrBroker, SearchHit};
use crate::fx;
use crate::opportunities;
use crate::prices;
use crate::securities;
use crate::watchlist;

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
    /// Where the price came from: `"ibkr"` — the live position feed; `"stored"`
    /// — fire's prices table (agent-sourced); null when there is no price.
    price_source: Option<&'static str>,
    /// Unix seconds when a stored price was learned; null otherwise.
    price_as_of: Option<i64>,
    /// The current opportunity judgment's score, 0..1; null when fire has not
    /// judged this security yet.
    opportunity_score: Option<f64>,
    /// When the judgment was learned (unix seconds); null with the score.
    opportunity_as_of: Option<i64>,
    /// The judgment's prose why; null with the score.
    opportunity_reasoning: Option<String>,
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
        .route("/api/search", get(search_api))
        .route("/api/watchlist", get(watchlist_api).post(add_to_watchlist))
        .with_state(state);
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("web: server error: {e}");
    }
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

/// The price a row shows, and where it came from: the broker's live feed when
/// it has one, otherwise the stored price the agent pipeline found. A stored
/// price whose currency has no stored FX rate is refused conversion — its
/// currency is reported as missing rather than shown unconverted.
#[allow(clippy::too_many_arguments)]
fn resolve_price(
    has_position: bool,
    pos_price: Option<f64>,
    pos_currency: &str,
    conid: i32,
    stored_by_conid: &HashMap<i32, &prices::StoredPrice>,
    rates: &HashMap<(String, String), f64>,
    missing: &mut Vec<String>,
) -> (Option<f64>, Option<&'static str>, Option<i64>) {
    if has_position {
        return (
            pos_price.and_then(|p| to_eur(p, pos_currency, rates)),
            Some("ibkr"),
            None,
        );
    }
    match stored_by_conid.get(&conid) {
        Some(s) => {
            if s.currency != DISPLAY_CURRENCY {
                let key = (s.currency.clone(), DISPLAY_CURRENCY.to_string());
                if !rates.contains_key(&key) {
                    missing.push(s.currency.clone());
                }
            }
            (
                to_eur(s.price, &s.currency, rates),
                Some("stored"),
                Some(s.fetched_at),
            )
        }
        None => (None, None, None),
    }
}

async fn securities_api(State(state): State<AppState>) -> Json<SecuritiesResponse> {
    // Reference data and FX rates from the database, opened read-only so a GET
    // can never create or modify files. A missing or unreadable DB yields no
    // rows; the sync jobs create and fill the tables within seconds of
    // startup.
    let (reference, rates, stored, opportunity_rows, mut rates_error) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let reference = securities::load_all(&conn).unwrap_or_else(|e| {
                    eprintln!("web: could not load securities table: {e}");
                    Vec::new()
                });
                let stored = prices::load_prices(&conn).unwrap_or_else(|e| {
                    eprintln!("web: could not load prices table: {e}");
                    Vec::new()
                });
                let opportunity_rows =
                    opportunities::load_opportunities(&conn).unwrap_or_else(|e| {
                        eprintln!("web: could not load opportunities table: {e}");
                        Vec::new()
                    });
                match fx::load_rates(&conn) {
                    Ok(rates) => (reference, rates, stored, opportunity_rows, None),
                    Err(e) => {
                        eprintln!("web: could not load fx_rates table: {e}");
                        (
                            reference,
                            HashMap::new(),
                            stored,
                            opportunity_rows,
                            Some(format!("fx rates unavailable: {e}")),
                        )
                    }
                }
            }
            Err(e) => {
                eprintln!("web: could not open database: {e}");
                (Vec::new(), HashMap::new(), Vec::new(), Vec::new(), None)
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

    // Currencies actually held but missing a stored rate: the UI banner
    // explains that those rows could not be converted, instead of showing
    // wrong numbers. Watchlist-only entries (no live position) are excluded —
    // nothing about them needs converting.
    let mut missing: Vec<String> = Vec::new();
    let stored_by_conid: HashMap<i32, &prices::StoredPrice> =
        stored.iter().map(|s| (s.conid, s)).collect();
    let opportunities_by_conid: HashMap<i32, &opportunities::StoredOpportunity> =
        opportunity_rows.iter().map(|o| (o.conid, o)).collect();
    let rows = reference
        .into_iter()
        .map(|d| {
            let pos = live.as_ref().and_then(|holdings| {
                holdings
                    .iter()
                    .find(|p| p.security.symbol == d.symbol && p.security.exchange == d.exchange)
            });
            if pos.is_some() && d.currency != DISPLAY_CURRENCY {
                let key = (d.currency.clone(), DISPLAY_CURRENCY.to_string());
                if !rates.contains_key(&key) {
                    missing.push(d.currency.clone());
                }
            }
            // Price: the broker's live feed when it has one, otherwise the
            // stored price the agent pipeline found, converted to the display
            // currency like every other monetary field here.
            let (market_price, price_source, price_as_of) = resolve_price(
                pos.is_some(),
                pos.map(|p| p.market_price),
                &d.currency,
                d.conid,
                &stored_by_conid,
                &rates,
                &mut missing,
            );
            let opp = opportunities_by_conid.get(&d.conid).copied();
            UiRow {
                conid: d.conid,
                symbol: d.symbol,
                long_name: d.long_name,
                quantity: pos.map(|p| p.quantity),
                average_cost: pos.and_then(|p| to_eur(p.average_cost, &d.currency, &rates)),
                market_price,
                market_value: pos.and_then(|p| to_eur(p.market_value, &d.currency, &rates)),
                unrealized_pnl: pos.and_then(|p| to_eur(p.unrealized_pnl, &d.currency, &rates)),
                price_source,
                price_as_of,
                opportunity_score: opp.map(|o| o.score),
                opportunity_as_of: opp.map(|o| o.fetched_at),
                opportunity_reasoning: opp.map(|o| o.reasoning.clone()),
            }
        })
        .collect();

    if rates_error.is_none() {
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            rates_error = Some(format!(
                "no stored FX rate for {} -> {DISPLAY_CURRENCY}",
                missing.join(", ")
            ));
        }
    }

    Json(SecuritiesResponse {
        rows,
        live_error,
        rates_error,
    })
}

/// Open a broker connection on the next round-robin client-id slot.
async fn connect_broker(state: &AppState) -> Result<IbkrBroker, String> {
    let slot = state.next_slot.fetch_add(1, Ordering::Relaxed) % CLIENT_ID_SLOTS;
    let client_id = CLIENT_ID_BASE + slot as i32;
    IbkrBroker::connect(&state.broker_addr, client_id)
        .await
        .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

#[derive(Serialize)]
struct SearchResponse {
    hits: Vec<SearchHit>,
    error: Option<String>,
}

/// Security search for the add modal. One character is too few to mean
/// anything (and IBKR's search is noisy on short prefixes), so shorter input
/// returns no hits without touching the broker.
async fn search_api(
    State(state): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> Json<SearchResponse> {
    let pattern = q.q.trim();
    if pattern.chars().count() < 2 {
        return Json(SearchResponse {
            hits: Vec::new(),
            error: None,
        });
    }
    match connect_broker(&state).await {
        Ok(broker) => match broker.search(pattern).await {
            Ok(hits) => Json(SearchResponse { hits, error: None }),
            Err(e) => Json(SearchResponse {
                hits: Vec::new(),
                error: Some(e.to_string()),
            }),
        },
        Err(e) => Json(SearchResponse {
            hits: Vec::new(),
            error: Some(e),
        }),
    }
}

#[derive(Serialize)]
struct WatchlistResponse {
    conids: Vec<i32>,
    error: Option<String>,
}

/// The curated universe: which conids are on the watchlist. Read-only — a
/// missing table reads as empty, never as an error.
async fn watchlist_api(State(state): State<AppState>) -> Json<WatchlistResponse> {
    let opened = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY);
    match opened {
        Ok(conn) => match watchlist::list(&conn) {
            Ok(conids) => Json(WatchlistResponse {
                conids,
                error: None,
            }),
            Err(e) => Json(WatchlistResponse {
                conids: Vec::new(),
                error: Some(e.to_string()),
            }),
        },
        Err(e) => Json(WatchlistResponse {
            conids: Vec::new(),
            error: Some(e.to_string()),
        }),
    }
}

#[derive(Deserialize)]
struct AddRequest {
    conid: i32,
}

#[derive(Serialize)]
struct AddResponse {
    added: bool,
    error: Option<String>,
}

/// Add a security to the watchlist. The conid alone identifies the listing;
/// fire fetches the full reference data from the broker and persists it with
/// the watchlist row in one transaction, so the entry is a first-class citizen
/// of the `securities` table from the moment it is added.
async fn add_to_watchlist(
    State(state): State<AppState>,
    Json(req): Json<AddRequest>,
) -> Json<AddResponse> {
    let broker = match connect_broker(&state).await {
        Ok(b) => b,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e),
            })
        }
    };
    let details = match broker.lookup_security(req.conid).await {
        Ok(d) => d,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e.to_string()),
            })
        }
    };
    // The only write path in the web layer: opened read-write on purpose.
    let mut conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            return Json(AddResponse {
                added: false,
                error: Some(e.to_string()),
            })
        }
    };
    match watchlist::add(&mut conn, &details) {
        Ok(added) => Json(AddResponse { added, error: None }),
        Err(e) => Json(AddResponse {
            added: false,
            error: Some(e.to_string()),
        }),
    }
}
