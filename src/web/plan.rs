use axum::extract::State;
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::fx;
use crate::fx::to_eur;
use crate::ideal;
use crate::planner;
use crate::prices;
use crate::securities;
use crate::settings;
use crate::sync;

use super::{AppState, DISPLAY_CURRENCY};

#[derive(Serialize)]
struct NextTrade {
    conid: i32,
    symbol: String,
    side: String,
    quantity: Option<f64>,
    amount_eur: Option<f64>,
    reason: String,
}

#[derive(Serialize)]
struct SellRow {
    conid: i32,
    symbol: String,
    quantity: f64,
    reason: String,
    updated_at: i64,
    amount_eur: Option<f64>,
    pct_of_position: Option<f64>,
}

#[derive(Serialize)]
struct TradeRow {
    #[serde(flatten)]
    trade: crate::executor::StoredTrade,
    amount_eur: Option<f64>,
}

#[derive(Serialize)]
pub struct PlanResponse {
    buys: Vec<planner::StoredPlanBuy>,
    sells: Vec<SellRow>,
    trades: Vec<TradeRow>,
    cash_eur: Option<f64>,
    budget_now_eur: Option<f64>,
    projected_deposits_eur: f64,
    plan_total_eur: f64,
    next_trade: Option<NextTrade>,
    next_window_at: Option<i64>,
}

pub async fn plan_api(State(state): State<AppState>) -> Json<PlanResponse> {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => {
            let buys = planner::load_plan(&conn).unwrap_or_default();
            let raw_sells = planner::load_sells(&conn).unwrap_or_default();
            let trades = crate::executor::load_trades(&conn, 50).unwrap_or_default();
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

#[derive(Serialize)]
pub struct PlannerInterval {
    pub value: i64,
    pub unit: String,
    pub min_trade_value: f64,
    pub manual_decay_months: i64,
}

#[derive(Deserialize)]
pub struct PlannerIntervalRequest {
    pub value: i64,
    pub unit: String,
    pub min_trade_value: Option<f64>,
    pub manual_decay_months: Option<i64>,
}

pub async fn planner_interval_api(State(state): State<AppState>) -> Json<PlannerInterval> {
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
            manual_decay_months: planner::manual_decay_months(&conn),
        }),
        Err(e) => {
            eprintln!("web: could not open database for planner interval: {e}");
            Json(PlannerInterval {
                value: planner::DEFAULT_INTERVAL_VALUE,
                unit: planner::DEFAULT_INTERVAL_UNIT.to_string(),
                min_trade_value: settings::DEFAULT_MIN_TRADE,
                manual_decay_months: planner::DEFAULT_MANUAL_DECAY_MONTHS,
            })
        }
    }
}

pub async fn set_planner_interval_api(
    State(state): State<AppState>,
    Json(req): Json<PlannerIntervalRequest>,
) -> Json<PlannerInterval> {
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
                if let Some(months) = req.manual_decay_months {
                    if (1..=24).contains(&months) {
                        let _ =
                            settings::set(&conn, planner::MANUAL_DECAY_MONTHS, &months.to_string());
                    }
                }
            }
            Err(e) => eprintln!("web: could not open database for planner interval: {e}"),
        }
    }
    Json(planner_interval_api(State(state)).await.0)
}

#[derive(Serialize)]
pub struct ExecutorInterval {
    pub minutes: i64,
}

#[derive(Deserialize)]
pub struct ExecutorIntervalRequest {
    pub minutes: i64,
}

pub async fn executor_interval_api(State(state): State<AppState>) -> Json<ExecutorInterval> {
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

pub async fn set_executor_interval_api(
    State(state): State<AppState>,
    Json(req): Json<ExecutorIntervalRequest>,
) -> Json<ExecutorInterval> {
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
