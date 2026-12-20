use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::broker::TradingMode;
use crate::convictions;
use crate::ideal::{self, IdealParams, IdealWeight};
use crate::securities;
use crate::settings;
use crate::sync;

use super::AppState;

#[derive(Serialize)]
pub struct IdealResponse {
    params: IdealParams,
    weights: Vec<IdealWeight>,
}

#[derive(Deserialize)]
pub struct IdealQuery {
    threshold: Option<f64>,
    strength: Option<f64>,
    max_cap_pct: Option<f64>,
    cash_mode: Option<String>,
    cash_value: Option<f64>,
}

#[derive(Deserialize)]
pub struct IdealRequest {
    threshold: f64,
    strength: f64,
    max_cap_pct: f64,
    cash_mode: String,
    cash_value: f64,
}

impl IdealQuery {
    pub fn preview_none() -> IdealQuery {
        IdealQuery {
            threshold: None,
            strength: None,
            max_cap_pct: None,
            cash_mode: None,
            cash_value: None,
        }
    }
}

pub async fn ideal_api(
    State(state): State<AppState>,
    Query(q): Query<IdealQuery>,
) -> Json<IdealResponse> {
    let (params, weights) =
        match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(conn) => {
                let mut params = ideal::params_from(&conn);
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

pub async fn set_ideal_api(
    State(state): State<AppState>,
    Json(req): Json<IdealRequest>,
) -> Json<IdealResponse> {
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

#[derive(Serialize)]
pub struct SyncResponse {
    interval_minutes: i64,
    synced_at: Option<i64>,
}

#[derive(Deserialize)]
pub struct SyncRequest {
    interval_minutes: i64,
}

pub async fn sync_api(State(state): State<AppState>) -> Json<SyncResponse> {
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

pub async fn set_sync_api(
    State(state): State<AppState>,
    Json(req): Json<SyncRequest>,
) -> Json<SyncResponse> {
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

#[derive(Serialize)]
pub struct TradingModeResponse {
    mode: String,
}

pub async fn trading_mode_api(State(state): State<AppState>) -> Json<TradingModeResponse> {
    let mode = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_trading_mode(&conn))
        .unwrap_or_default();
    Json(TradingModeResponse {
        mode: mode.as_str().to_string(),
    })
}

#[derive(Deserialize)]
pub struct TradingModeRequest {
    mode: String,
}

pub async fn set_trading_mode_api(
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

#[derive(Serialize, Debug)]
pub struct UiPrefsResponse {
    pub theme: String,
    pub refresh_seconds: u64,
}

pub async fn ui_prefs_api(State(state): State<AppState>) -> Json<UiPrefsResponse> {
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

#[derive(Deserialize)]
pub struct UiPrefsRequest {
    pub theme: Option<String>,
    pub refresh_seconds: Option<u64>,
}

pub async fn set_ui_prefs_api(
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

pub async fn config_api(State(state): State<AppState>) -> (StatusCode, Json<serde_json::Value>) {
    match Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "pairs": crate::config::all(&conn),
                "version": crate::config::config_version(&conn),
            })),
        ),
        Err(e) => {
            eprintln!("web: could not open database for config: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        }
    }
}

#[derive(Deserialize)]
pub struct ConfigSave {
    pub values: std::collections::BTreeMap<String, String>,
    pub version: u64,
}

pub async fn set_config_api(
    State(state): State<AppState>,
    Json(req): Json<ConfigSave>,
) -> (StatusCode, Json<serde_json::Value>) {
    let db_path = state.db_path.clone();
    let map = req.values;
    if !std::path::Path::new(&state.db_path).exists() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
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
            StatusCode::OK,
            Json(serde_json::json!({ "stored": outcome.stored })),
        ),
        Ok(Err(crate::config::SaveError::Invalid(e))) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        ),
        Ok(Err(crate::config::SaveError::Recreate(e))) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e })),
        ),
        Ok(Err(crate::config::SaveError::Stale)) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "settings changed elsewhere — reload and save again"
            })),
        ),
        Ok(Err(crate::config::SaveError::Server(e))) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("save task failed: {e}") })),
        ),
    }
}
