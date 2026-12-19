//! The web UI server.
//!
//! A tiny Axum app. The page plus a JSON API:
//!
//! - `GET /`                 the Alpine.js page (embedded at compile time, so
//!   the binary has no runtime file dependencies); the stored UI theme is
//!   injected into it so the first paint is already themed
//! - `GET/PUT /api/ui`       the UI's own preferences (theme, poll interval),
//!   stored in the `settings` table — the page keeps nothing in localStorage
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
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::routing::{get, put};
use axum::{Json, Router};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;

use crate::broker::{Broker, IbkrBroker, SearchHit, TradingMode};
use crate::convictions;
use crate::fire::{self, FireInputs, FirePlan};
use crate::fx;
use crate::fx::to_eur;
use crate::ideal::{self, IdealParams, IdealWeight};
use crate::nav;
use crate::opportunities;
use crate::planner;
use crate::prices;
use crate::securities;
use crate::settings;
use crate::sync;
use crate::timings;
use crate::watchlist;

/// The single-page UI, embedded at compile time.
const INDEX_HTML: &str = include_str!("../web/index.html");

/// Client ids for the API's per-request broker connections, round-robined so
/// concurrent requests never collide. 100 is ibg-controller, 101 the app,
/// 102-108 probes and jobs; this range is the web UI's.
const CLIENT_ID_BASE: i32 = 110;
const CLIENT_ID_SLOTS: usize = 10;

/// How many recent daily closes the per-security sparkline shows: about one
/// trading quarter.
const SPARKLINE_POINTS: usize = 90;

/// The currency every monetary value in the API is expressed in: the account's
/// base, and the one currency fire plans and displays in.
const DISPLAY_CURRENCY: &str = "EUR";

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
    // Reference data from the `securities` table, served so the
    // security-detail modal can show everything fire knows about a name.
    isin: String,
    cusip: Option<String>,
    security_type: String,
    industry: String,
    category: String,
    subcategory: String,
    stock_type: String,
    /// Primary listing venue, e.g. `"IBIS"`.
    exchange: String,
    /// Trading currency of the listing.
    currency: String,
    time_zone_id: String,
    size_increment: Option<f64>,
    suggested_size_increment: Option<f64>,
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
    /// Recent daily closes, oldest first, converted to `DISPLAY_CURRENCY` —
    /// the per-security sparkline's series. Null when history has not been
    /// synced for this security, when fewer than two closes exist, or when
    /// the listing's FX rate is missing (a wrong shape is worse than none).
    series: Option<Vec<f64>>,
    /// The current opportunity judgment's score, 0..1; null when fire has not
    /// judged this security yet.
    opportunity_score: Option<f64>,
    /// The deterministic contrarian score, 0..1, from the synced price
    /// history; null when history has not been synced for this security.
    contrarian_score: Option<f64>,
    /// When the contrarian signal was computed (unix seconds); null with the score.
    contrarian_as_of: Option<i64>,
    /// The step fire trades this name in right now.
    step: f64,
    /// The per-security trade switches (Sentinel's allow_buy / allow_sell).
    allow_buy: bool,
    allow_sell: bool,
    /// The user's venue override, when set (null = broker's primary venue).
    venue_override: Option<String>,
    /// When the judgment was learned (unix seconds); null with the score.
    opportunity_as_of: Option<i64>,
    /// The judgment's prose why; null with the score.
    opportunity_reasoning: Option<String>,
    /// The current 10-year conviction's score, 0..1; null when fire has not
    /// rated this security yet.
    conviction_score: Option<f64>,
    /// When the conviction was learned (unix seconds); null with the score.
    conviction_as_of: Option<i64>,
    /// The conviction's prose why; null with the score.
    conviction_reasoning: Option<String>,
    /// The current timing judgment's score, 0..1 (0.5 neutral, bidirectional:
    /// low scores are an active sell judgment of the moment); null when fire
    /// has not judged the moment yet.
    timing_score: Option<f64>,
    /// The score's band label — strong sell / sell / hold / buy / strong buy.
    timing_band: Option<&'static str>,
    /// When the timing judgment was learned (unix seconds); null with the score.
    timing_as_of: Option<i64>,
    /// The judgment's prose why; null with the score.
    timing_reasoning: Option<String>,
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
    /// Cash on hand, converted to the display currency; null when the
    /// account could not be read or its base currency has no stored rate.
    cash: Option<f64>,
    /// The account's base currency, as the broker states it.
    cash_currency: Option<String>,
    /// When the sync job last stored a broker picture; null before the first.
    synced_at: Option<i64>,
}

/// Serve the UI until the process exits.
/// The app's routes, built separately so tests exercise the same wiring the
/// server serves.
fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/securities", get(securities_api))
        .route("/api/securities/{conid}/switches", put(set_switches_api))
        .route("/api/securities/{conid}/venue", put(set_venue_api))
        .route("/api/search", get(search_api))
        .route("/api/watchlist", get(watchlist_api).post(add_to_watchlist))
        .route("/api/fire", get(fire_api).put(set_fire_api))
        .route("/api/performance", get(perf_api))
        .route("/api/sync", get(sync_api).put(set_sync_api))
        .route("/api/plan", get(plan_api))
        .route(
            "/api/planner",
            get(planner_interval_api).put(set_planner_interval_api),
        )
        .route(
            "/api/executor",
            get(executor_interval_api).put(set_executor_interval_api),
        )
        .route("/api/ideal", get(ideal_api).put(set_ideal_api))
        .route("/api/config", get(config_api).put(set_config_api))
        .route(
            "/api/trading-mode",
            get(trading_mode_api).put(set_trading_mode_api),
        )
        .route("/api/ui", get(ui_prefs_api).put(set_ui_prefs_api))
        .with_state(state)
}

pub async fn serve(listener: TcpListener, db_path: String, broker_addr: String) {
    let state = AppState {
        db_path,
        broker_addr,
        next_slot: Arc::new(AtomicUsize::new(0)),
    };
    let app = router(state);
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("web: server error: {e}");
    }
}

/// The placeholder in the page's inline theme script that the stored theme
/// replaces at serve time; if left unreplaced the script falls back to the
/// OS preference.
const UI_THEME_PLACEHOLDER: &str = "__FIRE_UI_THEME__";

async fn index(State(state): State<AppState>) -> (axum::http::HeaderMap, Html<String>) {
    // The page is embedded at compile time and changes often; never let a
    // browser keep a stale copy of it.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    // Inject the stored theme so the very first paint is already themed —
    // reading it client-side from the API would flash the wrong theme.
    // The value is fail-safe ("system" at worst) and validated to one of
    // three words, so it cannot break out of the string literal.
    let theme = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_ui_theme(&conn))
        .unwrap_or("system");
    (
        headers,
        Html(INDEX_HTML.replace(UI_THEME_PLACEHOLDER, theme)),
    )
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

/// A close series in the listing's currency, converted to the display
/// currency point by point. None when any point lacks a rate or fewer than
/// two closes exist — a chart needs a rate for every point, and one point
/// draws no line.
fn series_in_display_currency(
    closes: &[f64],
    currency: &str,
    rates: &HashMap<(String, String), f64>,
) -> Option<Vec<f64>> {
    if closes.len() < 2 {
        return None;
    }
    let mut out = Vec::with_capacity(closes.len());
    for c in closes {
        out.push(to_eur(*c, currency, rates)?);
    }
    Some(out)
}

/// One security's trade switches, as stored.
#[derive(serde::Serialize)]
struct SwitchesResponse {
    conid: i32,
    allow_buy: bool,
    allow_sell: bool,
}

/// Set the per-security trade switches: `{"allow_buy": false}` forbids buys,
/// `{"allow_sell": false}` forbids sells. Unknown conids are a 404, wrong
/// types a 422 — never a silent store.
async fn set_switches_api(
    State(state): State<AppState>,
    axum::extract::Path(conid): axum::extract::Path<i32>,
    Json(req): Json<SwitchesRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    if req.allow_buy.is_none() && req.allow_sell.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "nothing to set: pass allow_buy and/or allow_sell"})),
        )
            .into_response();
    }
    let conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for switches: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database unavailable"})),
            )
                .into_response();
        }
    };
    let known = match securities::set_switches(&conn, conid, req.allow_buy, req.allow_sell) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("web: could not store switches for {conid}: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };
    if !known {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
        )
            .into_response();
    }
    let sw = securities::load_switches(&conn)
        .ok()
        .and_then(|m| m.get(&conid).copied())
        .unwrap_or(securities::SecuritySwitches {
            allow_buy: true,
            allow_sell: true,
        });
    (
        StatusCode::OK,
        Json(SwitchesResponse {
            conid,
            allow_buy: sw.allow_buy,
            allow_sell: sw.allow_sell,
        }),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
struct SwitchesRequest {
    allow_buy: Option<bool>,
    allow_sell: Option<bool>,
}

/// One security's venue, as stored.
#[derive(serde::Serialize)]
struct VenueResponse {
    conid: i32,
    /// The broker's primary exchange for the listing.
    primary: String,
    /// The user's override, when set; null means the primary is used.
    venue_override: Option<String>,
    /// The venue fire actually routes to: the override when set, else primary.
    effective: String,
}

/// Set or clear the venue override: `{"exchange": "GETTEX"}` routes the
/// security there, `{"exchange": null}` returns to the primary. 404 for an
/// unknown conid, 400 for an empty exchange string.
async fn set_venue_api(
    State(state): State<AppState>,
    axum::extract::Path(conid): axum::extract::Path<i32>,
    Json(req): Json<VenueRequest>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    let exchange = match req.exchange {
        Some(e) if e.trim().is_empty() => {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": "exchange must be a non-empty venue code or null"}),
                ),
            )
                .into_response();
        }
        Some(e) => Some(e.trim().to_uppercase()),
        None => None,
    };
    let conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for venue: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database unavailable"})),
            )
                .into_response();
        }
    };
    let known = match securities::set_venue_override(&conn, conid, exchange.as_deref()) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("web: could not store venue for {conid}: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };
    if !known {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
        )
            .into_response();
    }
    let primary: String = conn
        .query_row(
            "SELECT exchange FROM securities WHERE conid = ?1",
            params![conid],
            |r| r.get(0),
        )
        .unwrap_or_default();
    let override_now: Option<String> = conn
        .query_row(
            "SELECT venue_override FROM securities WHERE conid = ?1",
            params![conid],
            |r| r.get(0),
        )
        .ok();
    // load_all applies the override, so its exchange is the effective venue.
    let effective = securities::load_all(&conn)
        .ok()
        .and_then(|v| v.into_iter().find(|d| d.conid == conid))
        .map(|d| d.exchange)
        .unwrap_or_else(|| primary.clone());
    (
        StatusCode::OK,
        Json(VenueResponse {
            conid,
            primary,
            venue_override: override_now,
            effective,
        }),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
struct VenueRequest {
    exchange: Option<String>,
}

async fn securities_api(State(state): State<AppState>) -> Json<SecuritiesResponse> {
    // Reference data and FX rates from the database, opened read-only so a GET
    // can never create or modify files. A missing or unreadable DB yields no
    // rows; the sync jobs create and fill the tables within seconds of
    // startup.
    let (
        reference,
        rates,
        stored,
        opportunity_rows,
        conviction_rows,
        timing_rows,
        positions,
        account,
        interval,
        mut rates_error,
    ) = match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => {
            let reference = securities::load_all(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load securities table: {e}");
                Vec::new()
            });
            let stored = prices::load_prices(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load prices table: {e}");
                Vec::new()
            });
            let opportunity_rows = opportunities::load_opportunities(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load opportunities table: {e}");
                Vec::new()
            });
            let conviction_rows = convictions::load_convictions(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load convictions table: {e}");
                Vec::new()
            });
            let timing_rows = timings::load_timings(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load timings table: {e}");
                Vec::new()
            });
            let positions = sync::load_positions(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load positions table: {e}");
                Vec::new()
            });
            let account = sync::load_account(&conn).unwrap_or_else(|e| {
                eprintln!("web: could not load account snapshot: {e}");
                None
            });
            let interval = sync::interval_secs(&conn);
            match fx::load_rates(&conn) {
                Ok(rates) => (
                    reference,
                    rates,
                    stored,
                    opportunity_rows,
                    conviction_rows,
                    timing_rows,
                    positions,
                    account,
                    interval,
                    None,
                ),
                Err(e) => {
                    eprintln!("web: could not load fx_rates table: {e}");
                    (
                        reference,
                        HashMap::new(),
                        stored,
                        opportunity_rows,
                        conviction_rows,
                        timing_rows,
                        positions,
                        account,
                        interval,
                        Some(format!("fx rates unavailable: {e}")),
                    )
                }
            }
        }
        Err(e) => {
            eprintln!("web: could not open database: {e}");
            (
                Vec::new(),
                HashMap::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                sync::DEFAULT_INTERVAL_MINUTES * 60,
                None,
            )
        }
    };

    // The picture is whatever the sync job stored; nothing here touches the
    // broker. A picture older than twice the heartbeat says so in the banner
    // instead of failing or spinning.
    let positions_by_conid: HashMap<i32, &sync::StoredPosition> =
        positions.iter().map(|p| (p.conid, p)).collect();
    let synced_at = account.as_ref().map(|a| a.synced_at);
    let live_error = match synced_at {
        None => Some("no broker picture stored yet".to_string()),
        Some(t) => {
            let age = unix_now() - t;
            if age > 2 * interval {
                Some(format!("broker picture is {} minutes old", age / 60))
            } else {
                None
            }
        }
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
    let convictions_by_conid: HashMap<i32, &convictions::StoredConviction> =
        conviction_rows.iter().map(|c| (c.conid, c)).collect();
    let timings_by_conid: HashMap<i32, &timings::StoredTiming> =
        timing_rows.iter().map(|t| (t.conid, t)).collect();
    // The per-security trade switches, read with their own read-only handle so
    // the big tuple above stays untouched.
    let (switches_by_conid, venue_by_conid, sparkline_by_conid) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let venues: HashMap<i32, Option<String>> =
                    match conn.prepare("SELECT conid, venue_override FROM securities") {
                        Ok(mut stmt) => stmt
                            .query_map([], |r| {
                                Ok((r.get::<_, i32>(0)?, r.get::<_, Option<String>>(1)?))
                            })
                            .map(|rows| rows.filter_map(|r| r.ok()).collect())
                            .unwrap_or_default(),
                        Err(_) => HashMap::new(),
                    };
                let sparklines = crate::history::load_sparkline_series(&conn, SPARKLINE_POINTS)
                    .unwrap_or_default();
                (
                    securities::load_switches(&conn).unwrap_or_default(),
                    venues,
                    sparklines,
                )
            }
            Err(_) => (HashMap::new(), HashMap::new(), HashMap::new()),
        };
    let signals_by_conid: HashMap<i32, crate::history::StoredSignal> =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => crate::history::load_all_signals(&conn)
                .map(|v| v.into_iter().map(|s| (s.conid, s)).collect())
                .unwrap_or_default(),
            Err(_) => HashMap::new(),
        };
    let rows = reference
        .into_iter()
        .map(|d| {
            let step = securities::effective_step(&d);
            let pos = positions_by_conid.get(&d.conid).copied();
            let pos_currency = pos.map(|p| p.currency.as_str()).unwrap_or(&d.currency);
            if pos.is_some() && pos_currency != DISPLAY_CURRENCY {
                let key = (pos_currency.to_string(), DISPLAY_CURRENCY.to_string());
                if !rates.contains_key(&key) {
                    missing.push(pos_currency.to_string());
                }
            }
            // Price: the stored broker picture when the sync job has one,
            // otherwise the stored price the agent pipeline found, converted
            // to the display currency like every other monetary field here.
            let (market_price, price_source, price_as_of) = resolve_price(
                pos.is_some(),
                pos.map(|p| p.market_price),
                pos_currency,
                d.conid,
                &stored_by_conid,
                &rates,
                &mut missing,
            );
            let opp = opportunities_by_conid.get(&d.conid).copied();
            let conv = convictions_by_conid.get(&d.conid).copied();
            let tim = timings_by_conid.get(&d.conid).copied();
            UiRow {
                conid: d.conid,
                symbol: d.symbol,
                long_name: d.long_name,
                isin: d.isin,
                cusip: d.cusip,
                security_type: d.security_type,
                industry: d.industry,
                category: d.category,
                subcategory: d.subcategory,
                stock_type: d.stock_type,
                exchange: d.exchange,
                currency: d.currency.clone(), // `series` below still borrows &d.currency
                time_zone_id: d.time_zone_id,
                size_increment: d.size_increment,
                suggested_size_increment: d.suggested_size_increment,
                quantity: pos.map(|p| p.quantity),
                average_cost: pos.and_then(|p| to_eur(p.average_cost, &p.currency, &rates)),
                market_price,
                market_value: pos.and_then(|p| to_eur(p.market_value, &p.currency, &rates)),
                unrealized_pnl: pos.and_then(|p| to_eur(p.unrealized_pnl, &p.currency, &rates)),
                price_source,
                price_as_of,
                series: sparkline_by_conid
                    .get(&d.conid)
                    .and_then(|closes| series_in_display_currency(closes, &d.currency, &rates)),
                opportunity_score: opp.map(|o| o.score),
                contrarian_score: signals_by_conid.get(&d.conid).map(|s| s.score),
                contrarian_as_of: signals_by_conid.get(&d.conid).map(|s| s.computed_at),
                opportunity_as_of: opp.map(|o| o.fetched_at),
                opportunity_reasoning: opp.map(|o| o.reasoning.clone()),
                conviction_score: conv.map(|c| c.score),
                conviction_as_of: conv.map(|c| c.updated_at),
                conviction_reasoning: conv.map(|c| c.rationale.clone()),
                timing_score: tim.map(|t| t.score),
                timing_band: tim.map(|t| timings::band_of(t.score)),
                timing_as_of: tim.map(|t| t.as_of),
                timing_reasoning: tim.map(|t| t.reasoning.clone()),
                step,
                allow_buy: switches_by_conid
                    .get(&d.conid)
                    .map(|s| s.allow_buy)
                    .unwrap_or(true),
                allow_sell: switches_by_conid
                    .get(&d.conid)
                    .map(|s| s.allow_sell)
                    .unwrap_or(true),
                venue_override: venue_by_conid.get(&d.conid).cloned().flatten(),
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

    // Cash: the account's base-currency total, converted like every other
    // monetary field; null when the account could not be read.
    let cash_eur = account
        .as_ref()
        .and_then(|a| to_eur(a.cash, &a.currency, &rates));
    let cash_currency = account
        .as_ref()
        .map(|a| a.currency.clone())
        .filter(|c| !c.is_empty());

    Json(SecuritiesResponse {
        rows,
        live_error,
        rates_error,
        cash: cash_eur,
        cash_currency,
        synced_at,
    })
}

/// Unix seconds now.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Open a broker connection on the next round-robin client-id slot.
async fn connect_broker(state: &AppState) -> Result<IbkrBroker, String> {
    let slot = state.next_slot.fetch_add(1, Ordering::Relaxed) % CLIENT_ID_SLOTS;
    let client_id = CLIENT_ID_BASE + slot as i32;
    // The stored trading switch rides on every connection: unless it is
    // explicitly live, the broker refuses all order-mutating calls.
    let mode = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_trading_mode(&conn))
        .unwrap_or_default();
    IbkrBroker::connect_with_mode(&state.broker_addr, client_id, mode)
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

/// The FIRE feasibility picture: today's value, the stated assumptions, and
/// the plan computed from them. When the assumptions are incomplete there is
/// no plan — the UI says so instead of guessing.
#[derive(Serialize)]
struct FireResponse {
    /// Today's portfolio value (base-currency net liquidation); null when the
    /// broker could not be reached.
    current_value_eur: Option<f64>,
    /// Set when the live picture could not be fetched.
    live_error: Option<String>,
    /// The four stated assumptions, as stored.
    inputs: FireInputsView,
    /// The computed plan; null while assumptions are incomplete.
    plan: Option<FirePlan>,
}

/// The four stated assumptions, as stored (null when unset or unparseable).
#[derive(Serialize)]
struct FireInputsView {
    monthly_deposit_eur: Option<f64>,
    monthly_expenses_eur: Option<f64>,
    inflation_pct: Option<f64>,
    return_pct: Option<f64>,
}

/// The PUT body: any subset of the four assumptions.
#[derive(Deserialize)]
struct FireRequest {
    monthly_deposit_eur: Option<f64>,
    monthly_expenses_eur: Option<f64>,
    inflation_pct: Option<f64>,
    return_pct: Option<f64>,
}

/// Read the four stated assumptions from the settings table.
fn fire_inputs(conn: &Connection) -> FireInputsView {
    let parse = |key: &str| settings::get(conn, key).and_then(|v| v.parse::<f64>().ok());
    FireInputsView {
        monthly_deposit_eur: parse(settings::MONTHLY_DEPOSIT_EUR),
        monthly_expenses_eur: parse(settings::MONTHLY_EXPENSES_EUR),
        inflation_pct: parse(settings::INFLATION_PCT),
        return_pct: parse(settings::RETURN_PCT),
    }
}

/// Today's value plus the stated assumptions, run through the pure plan.
async fn fire_view(state: &AppState) -> FireResponse {
    // Today's value is the stored account snapshot, not a live broker call.
    let (current_value, live_error) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let rates = fx::load_rates(&conn).unwrap_or_default();
                let interval = sync::interval_secs(&conn);
                match sync::load_account(&conn).unwrap_or_default() {
                    Some(account) => {
                        let age = unix_now() - account.synced_at;
                        let stale = (age > 2 * interval)
                            .then(|| format!("broker picture is {} minutes old", age / 60));
                        (
                            to_eur(account.net_liquidation, &account.currency, &rates),
                            stale,
                        )
                    }
                    None => (None, Some("no broker picture stored yet".to_string())),
                }
            }
            Err(e) => (None, Some(e.to_string())),
        };

    let inputs = match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
    {
        Ok(conn) => fire_inputs(&conn),
        Err(e) => {
            eprintln!("web: could not open database for fire inputs: {e}");
            FireInputsView {
                monthly_deposit_eur: None,
                monthly_expenses_eur: None,
                inflation_pct: None,
                return_pct: None,
            }
        }
    };

    let plan = match (
        current_value,
        inputs.monthly_deposit_eur,
        inputs.monthly_expenses_eur,
        inputs.inflation_pct,
        inputs.return_pct,
    ) {
        (Some(value), Some(deposit), Some(expenses), Some(inflation), Some(return_pct))
            if expenses > 0.0 =>
        {
            Some(fire::fire_plan(&FireInputs {
                current_value_eur: value,
                monthly_deposit_eur: deposit,
                monthly_expenses_eur: expenses,
                inflation_pct: inflation,
                return_pct,
            }))
        }
        _ => None,
    };

    FireResponse {
        current_value_eur: current_value,
        live_error,
        inputs,
        plan,
    }
}

async fn fire_api(State(state): State<AppState>) -> Json<FireResponse> {
    Json(fire_view(&state).await)
}

async fn set_fire_api(
    State(state): State<AppState>,
    Json(req): Json<FireRequest>,
) -> Json<FireResponse> {
    // Store the stated numbers; non-finite or negative values are refused per
    // key so one bad field cannot poison the rest.
    let conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for fire settings: {e}");
            return Json(fire_view(&state).await);
        }
    };
    let stated = [
        (settings::MONTHLY_DEPOSIT_EUR, req.monthly_deposit_eur),
        (settings::MONTHLY_EXPENSES_EUR, req.monthly_expenses_eur),
        (settings::INFLATION_PCT, req.inflation_pct),
        (settings::RETURN_PCT, req.return_pct),
    ];
    for (key, value) in stated {
        if let Some(v) = value.filter(|v| v.is_finite() && *v >= 0.0) {
            if let Err(e) = settings::set(&conn, key, &v.to_string()) {
                eprintln!("web: could not store {key}: {e}");
            }
        }
    }
    Json(fire_view(&state).await)
}

/// The global picture: unrealized and realized P&L summed across positions in
/// the display currency, plus the money-weighted annual return solved from
/// fire's own recorded NAV history.
#[derive(Serialize)]
struct PerfResponse {
    unrealized_eur: Option<f64>,
    realized_eur: Option<f64>,
    return_per_year: Option<f64>,
    /// The first recorded day (YYYYMMDD); null when nothing is recorded yet.
    since_day: Option<i64>,
    live_error: Option<String>,
    // The richer account tags from the last broker sync, converted to EUR.
    // Null when the gateway did not report them (or nothing synced yet).
    net_liquidation_eur: Option<f64>,
    buying_power_eur: Option<f64>,
    settled_cash_eur: Option<f64>,
    /// Raw SettledCashByDate ledger ("20261218:507.41;…"), base currency.
    settled_cash_by_date: Option<String>,
    accrued_cash_eur: Option<f64>,
    gross_position_value_eur: Option<f64>,
    equity_with_loan_eur: Option<f64>,
    available_funds_eur: Option<f64>,
    excess_liquidity_eur: Option<f64>,
    daily_pnl_eur: Option<f64>,
    broker_unrealized_eur: Option<f64>,
    broker_realized_eur: Option<f64>,
}

async fn perf_api(State(state): State<AppState>) -> Json<PerfResponse> {
    let (rates, positions, account, interval) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => (
                fx::load_rates(&conn).unwrap_or_default(),
                sync::load_positions(&conn).unwrap_or_default(),
                sync::load_account(&conn).unwrap_or_default(),
                sync::interval_secs(&conn),
            ),
            Err(e) => {
                eprintln!("web: could not open database for perf: {e}");
                (
                    HashMap::new(),
                    Vec::new(),
                    None,
                    sync::DEFAULT_INTERVAL_MINUTES * 60,
                )
            }
        };
    // The P&L picture is the stored one; the broker is not asked for anything.
    let (unrealized, realized) = {
        let mut unrealized = 0.0;
        let mut realized = 0.0;
        let mut complete = true;
        for p in &positions {
            match (
                to_eur(p.unrealized_pnl, &p.currency, &rates),
                to_eur(p.realized_pnl, &p.currency, &rates),
            ) {
                (Some(u), Some(r)) => {
                    unrealized += u;
                    realized += r;
                }
                _ => complete = false,
            }
        }
        (complete.then_some(unrealized), complete.then_some(realized))
    };
    let live_error = match account.as_ref().map(|a| a.synced_at) {
        None => Some("no broker picture stored yet".to_string()),
        Some(t) => {
            let age = unix_now() - t;
            if age > 2 * interval {
                Some(format!("broker picture is {} minutes old", age / 60))
            } else {
                None
            }
        }
    };
    let (return_per_year, since_day) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let series = nav::load_series(&conn).unwrap_or_default();
                let deposit = settings::get(&conn, settings::MONTHLY_DEPOSIT_EUR)
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.0);
                (
                    nav::money_weighted_annual_return(&series, deposit),
                    series.first().map(|p| p.day),
                )
            }
            Err(e) => {
                eprintln!("web: could not open database for nav history: {e}");
                (None, None)
            }
        };
    // The richer account tags, converted out of the account's base currency.
    let conv = |v: Option<f64>| {
        account
            .as_ref()
            .and_then(|a| v.and_then(|v| to_eur(v, &a.currency, &rates)))
    };
    Json(PerfResponse {
        unrealized_eur: unrealized,
        realized_eur: realized,
        return_per_year,
        since_day,
        live_error,
        net_liquidation_eur: conv(account.as_ref().map(|a| a.net_liquidation)),
        buying_power_eur: conv(account.as_ref().and_then(|a| a.buying_power)),
        settled_cash_eur: conv(account.as_ref().and_then(|a| a.settled_cash)),
        settled_cash_by_date: account
            .as_ref()
            .and_then(|a| a.settled_cash_by_date.clone()),
        accrued_cash_eur: conv(account.as_ref().and_then(|a| a.accrued_cash)),
        gross_position_value_eur: conv(account.as_ref().and_then(|a| a.gross_position_value)),
        equity_with_loan_eur: conv(account.as_ref().and_then(|a| a.equity_with_loan)),
        available_funds_eur: conv(account.as_ref().and_then(|a| a.available_funds)),
        excess_liquidity_eur: conv(account.as_ref().and_then(|a| a.excess_liquidity)),
        daily_pnl_eur: conv(account.as_ref().and_then(|a| a.daily_pnl)),
        broker_unrealized_eur: conv(account.as_ref().and_then(|a| a.broker_unrealized_pnl)),
        broker_realized_eur: conv(account.as_ref().and_then(|a| a.broker_realized_pnl)),
    })
}

/// The ideal portfolio: the stored knobs and the goal weights they produce.
#[derive(Serialize)]
struct IdealResponse {
    params: IdealParams,
    weights: Vec<IdealWeight>,
}

/// Live preview: slider positions that are not stored yet.
#[derive(Deserialize)]
struct IdealQuery {
    threshold: Option<f64>,
    strength: Option<f64>,
    max_cap_pct: Option<f64>,
    cash_mode: Option<String>,
    cash_value: Option<f64>,
}

#[derive(Deserialize)]
struct IdealRequest {
    threshold: f64,
    strength: f64,
    max_cap_pct: f64,
    cash_mode: String,
    cash_value: f64,
}

async fn ideal_api(
    State(state): State<AppState>,
    Query(q): Query<IdealQuery>,
) -> Json<IdealResponse> {
    let (params, weights) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let mut params = ideal::params_from(&conn);
                // Preview overrides: the sliders' unsaved positions win over the
                // stored ones, so dragging shows the shape before saving.
                if let Some(v) = q.threshold {
                    params.threshold = v;
                }
                if let Some(v) = q.strength {
                    params.strength = v;
                }
                if let Some(v) = q.max_cap_pct {
                    params.max_cap_pct = v;
                }
                if let Some(v) = q.cash_mode.as_deref() {
                    params.cash_mode = if v == "eur" {
                        ideal::CashMode::Eur
                    } else {
                        ideal::CashMode::Pct
                    };
                }
                if let Some(v) = q.cash_value {
                    params.cash_value = v;
                }
                let symbols: std::collections::HashMap<i32, String> = securities::load_all(&conn)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| (d.conid, d.symbol))
                    .collect();
                let scores: Vec<(String, f64)> = convictions::load_convictions(&conn)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|c| {
                        symbols
                            .get(&c.conid)
                            .map(|symbol| (symbol.clone(), c.score))
                    })
                    .collect();
                let total = ideal::portfolio_total(&conn).unwrap_or(0.0);
                (params, ideal::ideal_weights(&scores, &params, total))
            }
            Err(e) => {
                eprintln!("web: could not open database for ideal portfolio: {e}");
                (IdealParams::default(), Vec::new())
            }
        };
    Json(IdealResponse { params, weights })
}

async fn set_ideal_api(
    State(state): State<AppState>,
    Json(req): Json<IdealRequest>,
) -> Json<IdealResponse> {
    // Every knob is finite and inside its own range; an out-of-range value is
    // refused per key so the rest of the card still stores.
    let mut conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for ideal settings: {e}");
            return Json(
                ideal_api(State(state), Query(IdealQuery::preview_none()))
                    .await
                    .0,
            );
        }
    };
    let stated = [
        (settings::IDEAL_THRESHOLD, req.threshold, (0.0, 1.0)),
        (settings::IDEAL_STRENGTH, req.strength, (0.0, 20.0)),
        (settings::IDEAL_MAX_CAP_PCT, req.max_cap_pct, (0.0, 100.0)),
    ];
    // The cash hold is a mode plus a value: a percent at most 100, or a fixed
    // euro amount; an invalid pair is refused as a pair.
    let mode_ok = matches!(req.cash_mode.as_str(), "pct" | "eur");
    let value_ok = req.cash_value.is_finite()
        && req.cash_value >= 0.0
        && (req.cash_mode != "pct" || req.cash_value <= 100.0);
    if mode_ok && value_ok {
        let _ = settings::set(&conn, settings::IDEAL_CASH_MODE, &req.cash_mode);
        let _ = settings::set(
            &conn,
            settings::IDEAL_CASH_VALUE,
            &req.cash_value.to_string(),
        );
    }
    for (key, value, (lo, hi)) in stated {
        if value.is_finite() && value >= lo && value <= hi {
            if let Err(e) = settings::set(&conn, key, &value.to_string()) {
                eprintln!("web: could not store {key}: {e}");
            }
        }
    }
    // Knobs changed: the stored goal weights follow immediately.
    if let Err(e) = ideal::refresh(&mut conn) {
        eprintln!("web: could not refresh goal weights: {e}");
    }
    drop(conn);
    Json(
        ideal_api(State(state), Query(IdealQuery::preview_none()))
            .await
            .0,
    )
}

impl IdealQuery {
    /// No overrides: the stored knobs, as after a save.
    fn preview_none() -> IdealQuery {
        IdealQuery {
            threshold: None,
            strength: None,
            max_cap_pct: None,
            cash_mode: None,
            cash_value: None,
        }
    }
}

/// The sync heartbeat: how often the broker picture is refreshed, and when it
/// was last refreshed.
#[derive(Serialize)]
struct SyncResponse {
    interval_minutes: i64,
    synced_at: Option<i64>,
}

#[derive(Deserialize)]
struct SyncRequest {
    interval_minutes: i64,
}

/// The trading switch as the UI reads it: always a real mode, defaulting to
/// research when nothing is stored or the database cannot be opened.
#[derive(Serialize)]
struct TradingModeResponse {
    mode: String,
}

async fn trading_mode_api(State(state): State<AppState>) -> Json<TradingModeResponse> {
    let mode = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_trading_mode(&conn))
        .unwrap_or_default();
    Json(TradingModeResponse {
        mode: mode.as_str().to_string(),
    })
}

/// The UI's own preferences as the page reads them: the theme and how often
/// it polls, both fail-safe defaults when nothing is stored or the database
/// cannot be opened.
#[derive(Serialize, Debug)]
struct UiPrefsResponse {
    theme: String,
    refresh_seconds: u64,
}

async fn ui_prefs_api(State(state): State<AppState>) -> Json<UiPrefsResponse> {
    let (theme, refresh_seconds) =
        Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()
            .map(|conn| {
                (
                    settings::get_ui_theme(&conn).to_string(),
                    settings::get_ui_refresh_seconds(&conn),
                )
            })
            .unwrap_or_else(|| {
                (
                    settings::UI_THEMES[0].to_string(),
                    settings::DEFAULT_UI_REFRESH_SECONDS,
                )
            });
    Json(UiPrefsResponse {
        theme,
        refresh_seconds,
    })
}

/// Partial update: only the fields present are written, everything else keeps
/// its stored value.
#[derive(Deserialize)]
struct UiPrefsRequest {
    theme: Option<String>,
    refresh_seconds: Option<u64>,
}

/// The write door for the UI prefs: invalid values are a 400, never coerced.
async fn set_ui_prefs_api(
    State(state): State<AppState>,
    Json(req): Json<UiPrefsRequest>,
) -> Result<Json<UiPrefsResponse>, (StatusCode, String)> {
    if let Some(theme) = &req.theme {
        if !settings::UI_THEMES.contains(&theme.as_str()) {
            return Err((
                StatusCode::BAD_REQUEST,
                "theme must be \"system\", \"latte\" or \"mocha\"".to_string(),
            ));
        }
    }
    if let Some(secs) = req.refresh_seconds {
        if secs > settings::MAX_UI_REFRESH_SECONDS {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "refresh_seconds must be 0 (off) or at most {secs_max}",
                    secs_max = settings::MAX_UI_REFRESH_SECONDS
                ),
            ));
        }
    }
    match Connection::open(&state.db_path) {
        Ok(conn) => {
            if let Some(theme) = &req.theme {
                settings::set_ui_theme(&conn, theme)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            }
            if let Some(secs) = req.refresh_seconds {
                settings::set_ui_refresh_seconds(&conn, secs)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            }
        }
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
    Ok(Json(ui_prefs_api(State(state)).await.0))
}

#[derive(Deserialize)]
struct TradingModeRequest {
    mode: String,
}

/// The write door for the switch: only the two real modes are accepted —
/// anything else is a 400, never a coerced value.
async fn set_trading_mode_api(
    State(state): State<AppState>,
    Json(req): Json<TradingModeRequest>,
) -> Result<Json<TradingModeResponse>, (StatusCode, String)> {
    let mode = TradingMode::parse(&req.mode);
    if mode.as_str() != req.mode.trim().to_ascii_lowercase() {
        return Err((
            StatusCode::BAD_REQUEST,
            "mode must be \"research\" or \"live\"".to_string(),
        ));
    }
    match Connection::open(&state.db_path) {
        Ok(mut conn) => {
            settings::set_trading_mode(&mut conn, mode)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        Err(e) => return Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
    Ok(Json(trading_mode_api(State(state)).await.0))
}

async fn sync_api(State(state): State<AppState>) -> Json<SyncResponse> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => Json(SyncResponse {
            interval_minutes: sync::interval_secs(&conn) / 60,
            synced_at: sync::load_account(&conn)
                .unwrap_or_default()
                .map(|a| a.synced_at),
        }),
        Err(e) => {
            eprintln!("web: could not open database for sync settings: {e}");
            Json(SyncResponse {
                interval_minutes: sync::DEFAULT_INTERVAL_MINUTES,
                synced_at: None,
            })
        }
    }
}

async fn set_sync_api(
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Json<SyncResponse> {
    // A heartbeat of zero or less would mean "never sync"; refuse it.
    if req.interval_minutes >= 1 {
        match Connection::open(&state.db_path) {
            Ok(conn) => {
                if let Err(e) = settings::set(
                    &conn,
                    sync::INTERVAL_MINUTES,
                    &req.interval_minutes.to_string(),
                ) {
                    eprintln!("web: could not store sync interval: {e}");
                }
            }
            Err(e) => eprintln!("web: could not open database for sync settings: {e}"),
        }
    }
    Json(sync_api(State(state)).await.0)
}

/// What the executor will trade in the next window, if anything — the single
/// most important row of the plan for "what happens if it goes live".
#[derive(Serialize)]
struct NextTrade {
    conid: i32,
    symbol: String,
    side: String,
    /// Units when known at plan time; the EUR amount otherwise.
    quantity: Option<f64>,
    amount_eur: Option<f64>,
    reason: String,
}

/// The planner's current plan plus the trades ledger: what the incoming
/// money would buy, what the exit lifecycle wants to sell, what fire has
/// actually traded — and exactly what the executor would do next.
/// One planned sell, as the UI shows it: units plus the EUR value and the
/// share of the current holding the sale represents.
#[derive(Serialize)]
struct SellRow {
    conid: i32,
    symbol: String,
    quantity: f64,
    /// The reason as prose (`planner::humanize_reason`); the DB keeps the tag.
    reason: String,
    updated_at: i64,
    /// The sale's value in the display currency, when a price is known.
    amount_eur: Option<f64>,
    /// quantity / current holding, 0..1, when the position is known.
    pct_of_position: Option<f64>,
}

/// A ledger row as the UI sees it: the stored trade plus its filled value
/// converted to the display currency.
#[derive(Serialize)]
struct TradeRow {
    #[serde(flatten)]
    trade: crate::executor::StoredTrade,
    /// quantity × price converted to the display currency; null without a rate.
    amount_eur: Option<f64>,
}

#[derive(Serialize)]
struct PlanResponse {
    buys: Vec<planner::StoredPlanBuy>,
    sells: Vec<SellRow>,
    trades: Vec<TradeRow>,
    /// Cash on hand, in the display currency.
    cash_eur: Option<f64>,
    /// Cash deployable right now (cash minus the goal's cash hold) — what a
    /// live executor could actually spend in one window.
    budget_now_eur: Option<f64>,
    /// The 12-month deposit projection the plan includes, in EUR.
    projected_deposits_eur: f64,
    /// The full plan's total, in EUR — a projection, not money on hand.
    plan_total_eur: f64,
    next_trade: Option<NextTrade>,
    /// Unix seconds when the next executor window opens (last run + the
    /// configured interval), for the plan card's countdown; null when the
    /// executor has never run.
    next_window_at: Option<i64>,
}

async fn plan_api(State(state): State<AppState>) -> Json<PlanResponse> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => {
            let buys = planner::load_plan(&conn).unwrap_or_default();
            let raw_sells = planner::load_sells(&conn).unwrap_or_default();
            let trades = crate::executor::load_trades(&conn, 50).unwrap_or_default();
            // Reasons reach the UI as prose; the database keeps the raw tags.
            let ui_buys: Vec<planner::StoredPlanBuy> = buys
                .iter()
                .cloned()
                .map(|mut b| {
                    b.reason = planner::humanize_reason(&b.reason);
                    b
                })
                .collect();
            let rates = fx::load_rates(&conn).unwrap_or_default();
            let positions = sync::load_positions(&conn).unwrap_or_default();
            // Trades too, plus each fill's value in the display currency.
            let ui_trades: Vec<TradeRow> = trades
                .iter()
                .map(|t| {
                    let mut t = t.clone();
                    t.reason = planner::humanize_reason(&t.reason);
                    TradeRow {
                        amount_eur: to_eur(t.quantity * t.price, &t.currency, &rates),
                        trade: t,
                    }
                })
                .collect();
            let stored_prices = prices::load_prices(&conn).unwrap_or_default();
            // Each sell's EUR value and its share of the holding, so the UI can
            // badge it as "SELL €125 NVD (11%)".
            let sells: Vec<SellRow> = raw_sells
                .iter()
                .map(|s| {
                    let pos = positions.iter().find(|p| p.conid == s.conid);
                    let (price, currency) = match pos {
                        Some(p) => (Some(p.market_price), p.currency.clone()),
                        None => stored_prices
                            .iter()
                            .find(|p| p.conid == s.conid)
                            .map(|p| (Some(p.price), p.currency.clone()))
                            .unwrap_or((None, DISPLAY_CURRENCY.to_string())),
                    };
                    let amount_eur = price
                        .filter(|p| *p > 0.0)
                        .and_then(|p| to_eur(p * s.quantity, &currency, &rates));
                    let pct_of_position = pos
                        .filter(|p| p.quantity > 0.0)
                        .map(|p| (s.quantity / p.quantity).clamp(0.0, 1.0));
                    SellRow {
                        conid: s.conid,
                        symbol: s.symbol.clone(),
                        quantity: s.quantity,
                        reason: planner::humanize_reason(s.reason.as_str()),
                        updated_at: s.updated_at,
                        amount_eur,
                        pct_of_position,
                    }
                })
                .collect();
            let cash = sync::load_account(&conn)
                .unwrap_or_default()
                .and_then(|a| to_eur(a.cash, &a.currency, &rates));
            let params = ideal::params_from(&conn);
            let total = ideal::portfolio_total(&conn).unwrap_or(0.0);
            let hold = params.hold_eur(total);
            let budget_now_eur = cash.map(|c| (c - hold).max(0.0));
            let projected_deposits_eur = settings::get(&conn, settings::MONTHLY_DEPOSIT_EUR)
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(crate::fire::DEFAULT_MONTHLY_DEPOSIT_EUR)
                * planner::HORIZON_MONTHS;
            let plan_total_eur = buys.iter().map(|b| b.amount_eur).sum();
            let next_trade = crate::executor::pick_trade(&raw_sells, &buys).map(|t| {
                let symbol = securities::load_all(&conn)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|d| d.conid == t.conid)
                    .map(|d| d.symbol)
                    .unwrap_or_else(|| format!("conid {}", t.conid));
                NextTrade {
                    conid: t.conid,
                    symbol,
                    side: match t.side {
                        crate::broker::OrderAction::Buy => "buy".to_string(),
                        _ => "sell".to_string(),
                    },
                    quantity: t.quantity,
                    amount_eur: t.amount_eur,
                    reason: planner::humanize_reason(&t.reason),
                }
            });
            let next_window_at = settings::get(&conn, crate::executor::LAST_RUN)
                .and_then(|v| v.parse::<i64>().ok())
                .map(|t| t + crate::executor::interval_minutes(&conn) * 60);
            Json(PlanResponse {
                buys: ui_buys,
                sells,
                trades: ui_trades,
                next_window_at,
                cash_eur: cash,
                budget_now_eur,
                projected_deposits_eur,
                plan_total_eur,
                next_trade,
            })
        }
        Err(e) => {
            eprintln!("web: could not open database for plan: {e}");
            Json(PlanResponse {
                buys: Vec::new(),
                sells: Vec::new(),
                trades: Vec::new(),
                cash_eur: None,
                budget_now_eur: None,
                projected_deposits_eur: 0.0,
                plan_total_eur: 0.0,
                next_trade: None,
                next_window_at: None,
            })
        }
    }
}

/// The planner's clock: how often a new plan is computed, as a number and a
/// unit the UI offers as a dropdown.
#[derive(Serialize)]
struct PlannerInterval {
    value: i64,
    unit: String,
    min_trade_value: f64,
}

#[derive(Deserialize)]
struct PlannerIntervalRequest {
    value: i64,
    unit: String,
    min_trade_value: Option<f64>,
}

async fn planner_interval_api(State(state): State<AppState>) -> Json<PlannerInterval> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => Json(PlannerInterval {
            value: settings::get(&conn, planner::INTERVAL_VALUE)
                .and_then(|v| v.parse().ok())
                .unwrap_or(planner::DEFAULT_INTERVAL_VALUE),
            unit: settings::get(&conn, planner::INTERVAL_UNIT)
                .unwrap_or_else(|| planner::DEFAULT_INTERVAL_UNIT.to_string()),
            min_trade_value: settings::get(&conn, settings::PLANNER_MIN_TRADE)
                .and_then(|v| v.parse().ok())
                .unwrap_or(settings::DEFAULT_MIN_TRADE),
        }),
        Err(e) => {
            eprintln!("web: could not open database for planner interval: {e}");
            Json(PlannerInterval {
                value: planner::DEFAULT_INTERVAL_VALUE,
                unit: planner::DEFAULT_INTERVAL_UNIT.to_string(),
                min_trade_value: settings::DEFAULT_MIN_TRADE,
            })
        }
    }
}

async fn set_planner_interval_api(
    State(state): State<AppState>,
    Json(req): Json<PlannerIntervalRequest>,
) -> Json<PlannerInterval> {
    // Unknown units or out-of-range numbers are refused; the stored clock is
    // whatever the last valid save said.
    let unit_ok = matches!(req.unit.as_str(), "seconds" | "minutes" | "hours");
    if unit_ok && (0..=360).contains(&req.value) {
        match Connection::open(&state.db_path) {
            Ok(conn) => {
                let _ = settings::set(&conn, planner::INTERVAL_VALUE, &req.value.to_string());
                let _ = settings::set(&conn, planner::INTERVAL_UNIT, &req.unit);
                if let Some(min) = req.min_trade_value {
                    if min.is_finite() && min >= 0.0 {
                        let _ = settings::set(&conn, settings::PLANNER_MIN_TRADE, &min.to_string());
                    }
                }
            }
            Err(e) => eprintln!("web: could not open database for planner interval: {e}"),
        }
    }
    Json(planner_interval_api(State(state)).await.0)
}

#[derive(serde::Serialize)]
struct ExecutorInterval {
    minutes: i64,
}

#[derive(Deserialize)]
struct ExecutorIntervalRequest {
    minutes: i64,
}

async fn executor_interval_api(State(state): State<AppState>) -> Json<ExecutorInterval> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => Json(ExecutorInterval {
            minutes: crate::executor::interval_minutes(&conn),
        }),
        Err(e) => {
            eprintln!("web: could not open database for executor interval: {e}");
            Json(ExecutorInterval {
                minutes: crate::executor::DEFAULT_INTERVAL_MINUTES,
            })
        }
    }
}

async fn set_executor_interval_api(
    State(state): State<AppState>,
    Json(req): Json<ExecutorIntervalRequest>,
) -> Json<ExecutorInterval> {
    // Out of range is refused; the stored clock is whatever the last valid
    // save said.
    if (1..=1440).contains(&req.minutes) {
        match Connection::open(&state.db_path) {
            Ok(conn) => {
                let _ = settings::set(
                    &conn,
                    crate::executor::INTERVAL_MINUTES,
                    &req.minutes.to_string(),
                );
            }
            Err(e) => eprintln!("web: could not open database for executor interval: {e}"),
        }
    }
    Json(executor_interval_api(State(state)).await.0)
}

async fn config_api(
    State(state): State<AppState>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({
                "pairs": crate::config::all(&conn),
                "version": crate::config::config_version(&conn),
            })),
        ),
        Err(e) => {
            eprintln!("web: could not open database for config: {e}");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        }
    }
}

#[derive(serde::Deserialize)]
struct ConfigSave {
    values: std::collections::BTreeMap<String, String>,
    version: u64,
}

async fn set_config_api(
    State(state): State<AppState>,
    Json(req): Json<ConfigSave>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    // A tab holding an older feed must not revert a credential it never saw:
    // the save carries the version it read; the check itself lives inside
    // apply's transaction, so two concurrent saves cannot both pass.
    let db_path = state.db_path.clone();
    let map = req.values;
    // The save can shell out to docker for a gateway recreate; that blocking
    // leg runs off the async runtime so a slow compose never stalls a worker.
    if !std::path::Path::new(&state.db_path).exists() {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("the database {} is gone — restore it from backup", state.db_path)
            })),
        );
    }
    let version = req.version;
    let outcome = tokio::task::spawn_blocking(move || -> Result<_, crate::config::SaveError> {
        let mut conn = Connection::open(&db_path)
            .map_err(|e| crate::config::SaveError::Server(e.to_string()))?;
        crate::config::save_with(
            &mut conn,
            &map,
            &crate::config::gateway_env_path(),
            &crate::config::restart_gateway,
            Some(version),
        )
    })
    .await;
    match outcome {
        Ok(Ok(outcome)) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "stored": outcome.stored })),
        ),
        Ok(Err(crate::config::SaveError::Invalid(e))) => (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        ),
        Ok(Err(crate::config::SaveError::Recreate(e))) => (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e })),
        ),
        Ok(Err(crate::config::SaveError::Stale)) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "settings changed elsewhere — reload and save again"
            })),
        ),
        Ok(Err(crate::config::SaveError::Server(e))) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        ),
        Err(e) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("save task failed: {e}") })),
        ),
    }
}

#[cfg(test)]
mod config_api_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn state_at(root: &std::path::Path) -> AppState {
        let db = root.join("fire.sqlite");
        let conn = Connection::open(&db).unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        drop(conn);
        AppState {
            db_path: db.to_string_lossy().into_owned(),
            broker_addr: "127.0.0.1:4001".to_string(),
            next_slot: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("fire-web-tests").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn router_constructs_without_overlapping_routes() {
        // axum panics at construction on a duplicate route; that panic would
        // otherwise land inside a spawned task and take the UI down silently.
        let root = tmp("router");
        let state = state_at(&root);
        let _app = router(state);
    }

    #[tokio::test]
    async fn get_returns_every_key_the_ui_renders() {
        let root = tmp("get");
        let state = state_at(&root);
        let (code, Json(body)) = config_api(State(state)).await;
        assert_eq!(code, axum::http::StatusCode::OK);
        let pairs = body["pairs"].as_array().expect("array of pairs");
        let keys: Vec<&str> = pairs.iter().map(|p| p[0].as_str().unwrap()).collect();
        for key in crate::config::ALL_KEYS {
            assert!(keys.contains(key), "{key} missing from the config feed");
        }
    }

    #[tokio::test]
    async fn put_refuses_unknown_keys_and_non_loopback_web_addresses() {
        let state = state_at(&tmp("put-bad"));
        let mut values = std::collections::BTreeMap::new();
        values.insert("nope".to_string(), "1".to_string());
        let (code, _) = set_config_api(
            State(state.clone()),
            Json(ConfigSave { values, version: 0 }),
        )
        .await;
        assert_eq!(code, axum::http::StatusCode::BAD_REQUEST);

        let mut values = std::collections::BTreeMap::new();
        values.insert("web_addr".to_string(), "0.0.0.0:8090".to_string());
        let (code, Json(body)) = set_config_api(
            State(state.clone()),
            Json(ConfigSave { values, version: 0 }),
        )
        .await;
        assert_eq!(code, axum::http::StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("loopback"));

        // A stale version is refused before anything is stored.
        let mut values = std::collections::BTreeMap::new();
        values.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
        let (code, Json(body)) =
            set_config_api(State(state), Json(ConfigSave { values, version: 7 })).await;
        assert_eq!(code, axum::http::StatusCode::CONFLICT);
        assert!(body["error"].as_str().unwrap().contains("reload"));
    }

    #[tokio::test]
    async fn put_stores_a_loopback_web_address_without_touching_the_gateway() {
        let state = state_at(&tmp("put-ok"));
        let mut values = std::collections::BTreeMap::new();
        values.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
        let (code, Json(body)) =
            set_config_api(State(state), Json(ConfigSave { values, version: 0 })).await;
        assert_eq!(code, axum::http::StatusCode::OK);
        assert_eq!(body["stored"], serde_json::json!(1));
    }

    #[tokio::test]
    async fn ui_prefs_default_round_trip_and_refuse_bad_values() {
        let state = state_at(&tmp("ui"));
        // Defaults: system theme, default poll interval.
        let Json(prefs) = ui_prefs_api(State(state.clone())).await;
        assert_eq!(prefs.theme, "system");
        assert_eq!(prefs.refresh_seconds, settings::DEFAULT_UI_REFRESH_SECONDS);

        // Round trip, partial update.
        let prefs = set_ui_prefs_api(
            State(state.clone()),
            Json(UiPrefsRequest {
                theme: Some("mocha".to_string()),
                refresh_seconds: Some(0),
            }),
        )
        .await
        .expect("valid prefs are accepted")
        .0;
        assert_eq!(prefs.theme, "mocha");
        assert_eq!(prefs.refresh_seconds, 0);
        let Json(prefs) = ui_prefs_api(State(state.clone())).await;
        assert_eq!(prefs.theme, "mocha");
        assert_eq!(prefs.refresh_seconds, 0);

        // Bad theme and an absurd interval are refused, nothing stored.
        let err = set_ui_prefs_api(
            State(state.clone()),
            Json(UiPrefsRequest {
                theme: Some("banana".to_string()),
                refresh_seconds: None,
            }),
        )
        .await
        .expect_err("bad theme refused");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        let err = set_ui_prefs_api(
            State(state),
            Json(UiPrefsRequest {
                theme: None,
                refresh_seconds: Some(settings::MAX_UI_REFRESH_SECONDS + 1),
            }),
        )
        .await
        .expect_err("absurd interval refused");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn series_in_display_currency_converts_every_point_or_nothing() {
        let mut rates = HashMap::new();
        rates.insert(("USD".to_string(), "EUR".to_string()), 0.9);
        // EUR needs no rate; USD converts point by point.
        assert_eq!(
            series_in_display_currency(&[10.0, 11.0, 12.0], "EUR", &rates),
            Some(vec![10.0, 11.0, 12.0])
        );
        assert_eq!(
            series_in_display_currency(&[10.0, 20.0], "USD", &rates),
            Some(vec![9.0, 18.0])
        );
        // a missing rate sinks the whole series, not just one point
        assert_eq!(
            series_in_display_currency(&[10.0, 20.0], "GBP", &rates),
            None
        );
        // one point draws no line
        assert_eq!(series_in_display_currency(&[10.0], "EUR", &rates), None);
        assert_eq!(series_in_display_currency(&[], "EUR", &rates), None);
    }

    #[tokio::test]
    async fn index_injects_the_stored_theme_into_the_page() {
        let state = state_at(&tmp("index-theme"));
        // Default: the placeholder is replaced with "system".
        let (_headers, Html(html)) = index(State(state.clone())).await;
        assert!(!html.contains(UI_THEME_PLACEHOLDER));
        assert!(html.contains("\"system\""));

        // A stored theme reaches the inline script verbatim.
        let conn = Connection::open(&state.db_path).unwrap();
        settings::set_ui_theme(&conn, "latte").unwrap();
        drop(conn);
        let (_headers, Html(html)) = index(State(state)).await;
        assert!(html.contains("var stored = \"latte\";"));
    }
}

#[cfg(test)]
mod executor_api_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn state_at(root: &std::path::Path) -> AppState {
        let db = root.join("fire.sqlite");
        let conn = Connection::open(&db).unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        drop(conn);
        AppState {
            db_path: db.to_string_lossy().into_owned(),
            broker_addr: "127.0.0.1:4001".to_string(),
            next_slot: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("fire-web-tests").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn executor_door_defaults_validates_and_echoes() {
        let state = state_at(&tmp("executor-door"));
        // No stored row yet: the code default answers.
        let Json(got) = executor_interval_api(State(state.clone())).await;
        assert_eq!(got.minutes, crate::executor::DEFAULT_INTERVAL_MINUTES);

        let Json(got) = set_executor_interval_api(
            State(state.clone()),
            Json(ExecutorIntervalRequest { minutes: 45 }),
        )
        .await;
        assert_eq!(got.minutes, 45);

        // Out of range is refused: the stored clock does not move.
        for bad in [0i64, -5, 1441, i64::MAX] {
            let Json(got) = set_executor_interval_api(
                State(state.clone()),
                Json(ExecutorIntervalRequest { minutes: bad }),
            )
            .await;
            assert_eq!(got.minutes, 45, "bad {bad} was accepted");
        }
        let Json(got) = executor_interval_api(State(state)).await;
        assert_eq!(got.minutes, 45);
    }
}
