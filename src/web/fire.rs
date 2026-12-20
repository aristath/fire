use axum::extract::State;
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::fire::{self, FireInputs, FirePlan};
use crate::fx;
use crate::fx::to_eur;
use crate::settings;
use crate::sync;

use super::{unix_now, AppState};

#[derive(Serialize)]
pub struct FireResponse {
    pub current_value_eur: Option<f64>,
    pub live_error: Option<String>,
    pub inputs: FireInputsView,
    pub plan: Option<FirePlan>,
}

#[derive(Serialize)]
pub struct FireInputsView {
    pub monthly_deposit_eur: Option<f64>,
    pub monthly_expenses_eur: Option<f64>,
    pub inflation_pct: Option<f64>,
    pub return_pct: Option<f64>,
}

#[derive(Deserialize)]
pub struct FireRequest {
    pub monthly_deposit_eur: Option<f64>,
    pub monthly_expenses_eur: Option<f64>,
    pub inflation_pct: Option<f64>,
    pub return_pct: Option<f64>,
}

fn fire_inputs(conn: &Connection) -> FireInputsView {
    let parse = |key: &str| settings::get(conn, key).and_then(|v| v.parse::<f64>().ok());
    FireInputsView {
        monthly_deposit_eur: parse(settings::MONTHLY_DEPOSIT_EUR),
        monthly_expenses_eur: parse(settings::MONTHLY_EXPENSES_EUR),
        inflation_pct: parse(settings::INFLATION_PCT),
        return_pct: parse(settings::RETURN_PCT),
    }
}

async fn fire_view(state: &AppState) -> FireResponse {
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

pub async fn fire_api(State(state): State<AppState>) -> Json<FireResponse> {
    Json(fire_view(&state).await)
}

pub async fn set_fire_api(
    State(state): State<AppState>,
    Json(req): Json<FireRequest>,
) -> Json<FireResponse> {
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
