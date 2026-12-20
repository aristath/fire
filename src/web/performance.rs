use std::collections::HashMap;

use axum::extract::State;
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::fx;
use crate::fx::to_eur;
use crate::nav;
use crate::settings;
use crate::sync;

use super::{unix_now, AppState};

#[derive(Serialize)]
pub struct PerfResponse {
    pub unrealized_eur: Option<f64>,
    pub realized_eur: Option<f64>,
    pub return_per_year: Option<f64>,
    pub since_day: Option<i64>,
    pub live_error: Option<String>,
    pub net_liquidation_eur: Option<f64>,
    pub buying_power_eur: Option<f64>,
    pub settled_cash_eur: Option<f64>,
    pub settled_cash_by_date: Option<String>,
    pub accrued_cash_eur: Option<f64>,
    pub gross_position_value_eur: Option<f64>,
    pub equity_with_loan_eur: Option<f64>,
    pub available_funds_eur: Option<f64>,
    pub excess_liquidity_eur: Option<f64>,
    pub daily_pnl_eur: Option<f64>,
    pub broker_unrealized_eur: Option<f64>,
    pub broker_realized_eur: Option<f64>,
}

pub async fn perf_api(State(state): State<AppState>) -> Json<PerfResponse> {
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
