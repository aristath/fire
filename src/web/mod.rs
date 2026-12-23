use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Html;
use axum::routing::{get, post, put};
use axum::Router;
use rusqlite::{Connection, OpenFlags};
use tokio::net::TcpListener;

use crate::broker::IbkrBroker;
use crate::settings;

mod fire;
mod performance;
mod pipelines_api;
mod plan;
mod securities;
mod settings_api;
mod tests;
mod watchlist;

pub const CLIENT_ID_BASE: i32 = 110;
pub const CLIENT_ID_SLOTS: usize = 10;
pub const SPARKLINE_POINTS: usize = 90;
pub const DISPLAY_CURRENCY: &str = "EUR";

const INDEX_HTML: &str = include_str!("../../web/index.html");

const UI_THEME_PLACEHOLDER: &str = "__FIRE_UI_THEME__";

#[derive(Clone)]
pub struct AppState {
    pub db_path: String,
    pub broker_addr: String,
    pub next_slot: Arc<AtomicUsize>,
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/securities", get(securities::securities_api))
        .route(
            "/api/securities/{conid}/switches",
            put(securities::set_switches_api),
        )
        .route(
            "/api/securities/{conid}/venue",
            put(securities::set_venue_api),
        )
        .route(
            "/api/securities/{conid}/intent",
            post(securities::nudge_intent_api),
        )
        .route(
            "/api/securities/{conid}/remove",
            post(securities::remove_api),
        )
        .route("/api/search", get(watchlist::search_api))
        .route(
            "/api/watchlist",
            get(watchlist::watchlist_api).post(watchlist::add_to_watchlist),
        )
        .route("/api/fire", get(fire::fire_api).put(fire::set_fire_api))
        .route("/api/performance", get(performance::perf_api))
        .route(
            "/api/sync",
            get(settings_api::sync_api).put(settings_api::set_sync_api),
        )
        .route("/api/plan", get(plan::plan_api))
        .route(
            "/api/planner",
            get(plan::planner_interval_api).put(plan::set_planner_interval_api),
        )
        .route(
            "/api/planner/params",
            get(plan::planner_params_api).put(plan::set_planner_params_api),
        )
        .route(
            "/api/executor",
            get(plan::executor_interval_api).put(plan::set_executor_interval_api),
        )
        .route(
            "/api/ideal",
            get(settings_api::ideal_api).put(settings_api::set_ideal_api),
        )
        .route(
            "/api/config",
            get(settings_api::config_api).put(settings_api::set_config_api),
        )
        .route(
            "/api/trading-mode",
            get(settings_api::trading_mode_api).put(settings_api::set_trading_mode_api),
        )
        .route(
            "/api/ui",
            get(settings_api::ui_prefs_api).put(settings_api::set_ui_prefs_api),
        )
        .route("/api/pipelines", get(pipelines_api::list_pipelines))
        .route("/api/pipelines/running", get(pipelines_api::get_running))
        .route("/api/pipelines/{id}", put(pipelines_api::update_pipeline))
        .route(
            "/api/pipelines/{id}/run",
            post(pipelines_api::run_pipeline_now),
        )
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

async fn index(State(state): State<AppState>) -> (axum::http::HeaderMap, Html<String>) {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    let theme = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_ui_theme(&conn))
        .unwrap_or("system");
    (
        headers,
        Html(INDEX_HTML.replace(UI_THEME_PLACEHOLDER, theme)),
    )
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub async fn connect_broker(state: &AppState) -> Result<IbkrBroker, String> {
    let slot = state.next_slot.fetch_add(1, Ordering::Relaxed) % CLIENT_ID_SLOTS;
    let client_id = CLIENT_ID_BASE + slot as i32;
    let mode = Connection::open_with_flags(&state.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .map(|conn| settings::get_trading_mode(&conn))
        .unwrap_or_default();
    IbkrBroker::connect_with_mode(&state.broker_addr, client_id, mode)
        .await
        .map_err(|e| e.to_string())
}
