use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::convictions;
use crate::fx;
use crate::fx::to_eur;
use crate::opportunities;
use crate::planner;
use crate::prices;
use crate::securities;
use crate::sync;
use crate::timings;

use super::{unix_now, AppState, DISPLAY_CURRENCY, SPARKLINE_POINTS};

#[derive(Serialize)]
pub struct UiRow {
    pub conid: i32,
    pub symbol: String,
    pub long_name: String,
    pub isin: String,
    pub cusip: Option<String>,
    pub security_type: String,
    pub industry: String,
    pub category: String,
    pub subcategory: String,
    pub stock_type: String,
    pub exchange: String,
    pub currency: String,
    pub time_zone_id: String,
    pub size_increment: Option<f64>,
    pub suggested_size_increment: Option<f64>,
    pub quantity: Option<f64>,
    pub average_cost: Option<f64>,
    pub market_price: Option<f64>,
    pub market_value: Option<f64>,
    pub unrealized_pnl: Option<f64>,
    pub price_source: Option<&'static str>,
    pub price_as_of: Option<i64>,
    pub series: Option<Vec<f64>>,
    pub opportunity_score: Option<f64>,
    pub contrarian_score: Option<f64>,
    pub contrarian_as_of: Option<i64>,
    pub step: f64,
    pub allow_buy: bool,
    pub allow_sell: bool,
    pub manual_bias: f64,
    pub manual_bias_at: Option<i64>,
    pub steered_weight: Option<f64>,
    pub exiting: bool,
    pub venue_override: Option<String>,
    pub opportunity_as_of: Option<i64>,
    pub opportunity_reasoning: Option<String>,
    pub conviction_score: Option<f64>,
    pub conviction_as_of: Option<i64>,
    pub conviction_reasoning: Option<String>,
    pub timing_score: Option<f64>,
    pub timing_band: Option<&'static str>,
    pub timing_as_of: Option<i64>,
    pub timing_reasoning: Option<String>,
}

#[derive(Serialize)]
pub struct SecuritiesResponse {
    pub rows: Vec<UiRow>,
    pub live_error: Option<String>,
    pub rates_error: Option<String>,
    pub cash: Option<f64>,
    pub cash_currency: Option<String>,
    pub synced_at: Option<i64>,
}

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

pub fn series_in_display_currency(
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

#[derive(Serialize)]
struct SwitchesResponse {
    conid: i32,
    allow_buy: bool,
    allow_sell: bool,
}

#[derive(Deserialize)]
pub struct SwitchesRequest {
    allow_buy: Option<bool>,
    allow_sell: Option<bool>,
}

pub async fn set_switches_api(
    State(state): State<AppState>,
    Path(conid): Path<i32>,
    Json(req): Json<SwitchesRequest>,
) -> axum::response::Response {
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

#[derive(Deserialize)]
pub struct IntentRequest {
    side: String,
}

#[derive(Serialize)]
struct IntentResponse {
    conid: i32,
    bias: f64,
    updated_at: i64,
}

pub async fn nudge_intent_api(
    State(state): State<AppState>,
    Path(conid): Path<i32>,
    Json(req): Json<IntentRequest>,
) -> axum::response::Response {
    let delta = match req.side.as_str() {
        "buy" => 1.0,
        "sell" => -1.0,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "side must be buy or sell"})),
            )
                .into_response();
        }
    };
    let mut conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for intent: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database unavailable"})),
            )
                .into_response();
        }
    };
    if let Err(e) = conn.busy_timeout(std::time::Duration::from_secs(5)) {
        eprintln!("web: could not set intent database timeout: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "database unavailable"})),
        )
            .into_response();
    }
    if let Err(e) = securities::ensure(&conn) {
        eprintln!("web: could not ensure securities schema for intent: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "database error"})),
        )
            .into_response();
    }
    let bias = match securities::nudge_manual_bias(&conn, conid, delta, unix_now()) {
        Ok(Some(bias)) => bias,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
            )
                .into_response();
        }
        Err(e) => {
            eprintln!("web: could not store intent for {conid}: {e}");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            )
                .into_response();
        }
    };
    if let Err(e) = planner::recalculate(&mut conn, true) {
        eprintln!("web: intent stored but replan failed: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "intent saved, but the plan could not be recalculated"})),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(IntentResponse {
            conid,
            bias: bias.value,
            updated_at: bias.updated_at,
        }),
    )
        .into_response()
}

#[derive(Serialize)]
struct VenueResponse {
    conid: i32,
    primary: String,
    venue_override: Option<String>,
    effective: String,
}

#[derive(Serialize, Debug)]
pub struct RemoveResponse {
    pub conid: i32,
    pub status: &'static str,
}

pub async fn remove_api(
    State(state): State<AppState>,
    Path(conid): Path<i32>,
) -> Result<(StatusCode, Json<RemoveResponse>), (StatusCode, Json<serde_json::Value>)> {
    let mut conn = match Connection::open(&state.db_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("web: could not open database for removal: {e}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database unavailable"})),
            ));
        }
    };
    if let Err(e) = conn.busy_timeout(std::time::Duration::from_secs(5)) {
        eprintln!("web: could not set removal database timeout: {e}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "database unavailable"})),
        ));
    }
    if let Err(e) = securities::ensure(&conn) {
        eprintln!("web: could not ensure securities schema for removal: {e}");
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "database error"})),
        ));
    }
    let held = match conn.query_row(
        "SELECT position_quantity, allow_sell FROM securities WHERE conid = ?1",
        params![conid],
        |row| {
            Ok((
                row.get::<_, Option<f64>>(0)?.unwrap_or(0.0),
                row.get::<_, i64>(1)? != 0,
            ))
        },
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
            ));
        }
        Err(e) => {
            eprintln!("web: could not look up conid {conid} for removal: {e}");
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            ));
        }
    };
    let (quantity, allow_sell) = held;
    if quantity > 0.0 {
        if !allow_sell {
            return Err((
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "this security is still held and sells are disabled — \
                              re-enable sells before removing it"
                })),
            ));
        }
        if !securities::mark_exiting(&conn, conid).unwrap_or(false) {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
            ));
        }
        if let Err(e) = crate::settings::set(&conn, crate::executor::LAST_RUN, "") {
            eprintln!("web: could not clear the executor gate for the exit: {e}");
        }
        if let Err(e) = planner::recalculate(&mut conn, true) {
            eprintln!("web: security flagged for exit but replan failed: {e}");
        }
        return Ok((
            StatusCode::OK,
            Json(RemoveResponse {
                conid,
                status: "exiting",
            }),
        ));
    }
    match securities::remove_security(&conn, conid) {
        Ok(true) => Ok((
            StatusCode::OK,
            Json(RemoveResponse {
                conid,
                status: "removed",
            }),
        )),
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("unknown conid {conid}")})),
        )),
        Err(e) => {
            eprintln!("web: could not remove conid {conid}: {e}");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "database error"})),
            ))
        }
    }
}

#[derive(Deserialize)]
pub struct VenueRequest {
    exchange: Option<String>,
}

pub async fn set_venue_api(
    State(state): State<AppState>,
    Path(conid): Path<i32>,
    Json(req): Json<VenueRequest>,
) -> axum::response::Response {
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

pub async fn securities_api(State(state): State<AppState>) -> Json<SecuritiesResponse> {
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

    let mut missing: Vec<String> = Vec::new();
    let stored_by_conid: HashMap<i32, &prices::StoredPrice> =
        stored.iter().map(|s| (s.conid, s)).collect();
    let opportunities_by_conid: HashMap<i32, &opportunities::StoredOpportunity> =
        opportunity_rows.iter().map(|o| (o.conid, o)).collect();
    let convictions_by_conid: HashMap<i32, &convictions::StoredConviction> =
        conviction_rows.iter().map(|c| (c.conid, c)).collect();
    let timings_by_conid: HashMap<i32, &timings::StoredTiming> =
        timing_rows.iter().map(|t| (t.conid, t)).collect();
    let (
        switches_by_conid,
        manual_by_conid,
        venue_by_conid,
        exiting_by_conid,
        sparkline_by_conid,
        decayed_bias_by_conid,
    ) = match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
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
            let exiting: std::collections::HashSet<i32> = securities::load_exiting(&conn)
                .map(|v| v.into_iter().collect())
                .unwrap_or_default();
            let sparklines =
                crate::history::load_sparkline_series(&conn, SPARKLINE_POINTS).unwrap_or_default();
            let manual = securities::load_manual_biases(&conn).unwrap_or_default();
            let horizon_secs = planner::manual_decay_months(&conn) * 30 * 86_400;
            let now = unix_now();
            let decayed: HashMap<i32, f64> = manual
                .iter()
                .map(|(conid, m)| {
                    (
                        *conid,
                        planner::decayed_manual_bias(m.value, m.updated_at, now, horizon_secs),
                    )
                })
                .collect();
            (
                securities::load_switches(&conn).unwrap_or_default(),
                manual,
                venues,
                exiting,
                sparklines,
                decayed,
            )
        }
        Err(_) => (
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            std::collections::HashSet::new(),
            HashMap::new(),
            HashMap::new(),
        ),
    };
    let signals_by_conid: HashMap<i32, crate::history::StoredSignal> =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => crate::history::load_all_signals(&conn)
                .map(|v| v.into_iter().map(|s| (s.conid, s)).collect())
                .unwrap_or_default(),
            Err(_) => HashMap::new(),
        };
    let weight_step = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map(|conn| planner::params_from(&conn).manual_weight_step)
        .unwrap_or(planner::DEFAULT_MANUAL_WEIGHT_STEP);
    let steer_rows: Vec<(f64, f64)> = reference
        .iter()
        .map(|d| {
            let ai = convictions_by_conid
                .get(&d.conid)
                .and_then(|c| c.ideal_weight)
                .unwrap_or(0.0);
            let bias = decayed_bias_by_conid.get(&d.conid).copied().unwrap_or(0.0);
            (ai, bias)
        })
        .collect();
    let ai_vec: Vec<f64> = steer_rows.iter().map(|r| r.0).collect();
    let bias_vec: Vec<f64> = steer_rows.iter().map(|r| r.1).collect();
    let steered_by_conid: HashMap<i32, f64> = reference
        .iter()
        .map(|d| d.conid)
        .zip(planner::steered_weights(&ai_vec, &bias_vec, weight_step))
        .collect();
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
            let decayed_bias = decayed_bias_by_conid.get(&d.conid).copied().unwrap_or(0.0);
            let ai_ideal = conv.and_then(|c| c.ideal_weight);
            let steered_weight = if ai_ideal.is_some() || decayed_bias != 0.0 {
                steered_by_conid.get(&d.conid).copied()
            } else {
                None
            };
            let series = sparkline_by_conid
                .get(&d.conid)
                .and_then(|closes| series_in_display_currency(closes, &d.currency, &rates));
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
                currency: d.currency,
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
                series,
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
                manual_bias: manual_by_conid
                    .get(&d.conid)
                    .map(|m| m.value)
                    .unwrap_or(0.0),
                manual_bias_at: manual_by_conid.get(&d.conid).map(|m| m.updated_at),
                steered_weight,
                exiting: exiting_by_conid.contains(&d.conid),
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
