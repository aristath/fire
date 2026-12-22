#![cfg(test)]

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Html;
use axum::Json;
use rusqlite::Connection;

use crate::settings;

use super::securities::series_in_display_currency;
use super::settings_api::{
    config_api, set_config_api, set_ui_prefs_api, ui_prefs_api, ConfigSave, UiPrefsRequest,
};
use super::{index, router, AppState, UI_THEME_PLACEHOLDER};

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
    let root = tmp("router");
    let state = state_at(&root);
    let _app = router(state);
}

#[tokio::test]
async fn get_returns_every_key_the_ui_renders() {
    let root = tmp("get");
    let state = state_at(&root);
    let (code, Json(body)) = config_api(State(state)).await;
    assert_eq!(code, StatusCode::OK);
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
    assert_eq!(code, StatusCode::BAD_REQUEST);

    let mut values = std::collections::BTreeMap::new();
    values.insert("web_addr".to_string(), "0.0.0.0:8090".to_string());
    let (code, Json(body)) = set_config_api(
        State(state.clone()),
        Json(ConfigSave { values, version: 0 }),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("loopback"));

    let mut values = std::collections::BTreeMap::new();
    values.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
    let (code, Json(body)) =
        set_config_api(State(state), Json(ConfigSave { values, version: 7 })).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("reload"));
}

#[tokio::test]
async fn put_stores_a_loopback_web_address_without_touching_the_gateway() {
    let state = state_at(&tmp("put-ok"));
    let mut values = std::collections::BTreeMap::new();
    values.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
    let (code, Json(body)) =
        set_config_api(State(state), Json(ConfigSave { values, version: 0 })).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["stored"], serde_json::json!(1));
}

#[tokio::test]
async fn ui_prefs_default_round_trip_and_refuse_bad_values() {
    let state = state_at(&tmp("ui"));
    let Json(prefs) = ui_prefs_api(State(state.clone())).await;
    assert_eq!(prefs.theme, "system");
    assert_eq!(prefs.refresh_seconds, settings::DEFAULT_UI_REFRESH_SECONDS);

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
    assert_eq!(
        series_in_display_currency(&[10.0, 11.0, 12.0], "EUR", &rates),
        Some(vec![10.0, 11.0, 12.0])
    );
    assert_eq!(
        series_in_display_currency(&[10.0, 20.0], "USD", &rates),
        Some(vec![9.0, 18.0])
    );
    assert_eq!(
        series_in_display_currency(&[10.0, 20.0], "GBP", &rates),
        None
    );
    assert_eq!(series_in_display_currency(&[10.0], "EUR", &rates), None);
    assert_eq!(series_in_display_currency(&[], "EUR", &rates), None);
}

#[tokio::test]
async fn index_injects_the_stored_theme_into_the_page() {
    let state = state_at(&tmp("index-theme"));
    let (_headers, Html(html)) = index(State(state.clone())).await;
    assert!(!html.contains(UI_THEME_PLACEHOLDER));
    assert!(html.contains("\"system\""));

    let conn = Connection::open(&state.db_path).unwrap();
    settings::set_ui_theme(&conn, "latte").unwrap();
    drop(conn);
    let (_headers, Html(html)) = index(State(state)).await;
    assert!(html.contains("var stored = \"latte\";"));
}

#[tokio::test]
async fn executor_door_defaults_validates_and_echoes() {
    let state = state_at(&tmp("executor-door"));
    let Json(got) = super::plan::executor_interval_api(State(state.clone())).await;
    assert_eq!(got.minutes, crate::executor::DEFAULT_INTERVAL_MINUTES);

    let Json(got) = super::plan::set_executor_interval_api(
        State(state.clone()),
        Json(super::plan::ExecutorIntervalRequest { minutes: 45 }),
    )
    .await;
    assert_eq!(got.minutes, 45);

    for bad in [0i64, -5, 1441, i64::MAX] {
        let Json(got) = super::plan::set_executor_interval_api(
            State(state.clone()),
            Json(super::plan::ExecutorIntervalRequest { minutes: bad }),
        )
        .await;
        assert_eq!(got.minutes, 45, "bad {bad} was accepted");
    }
    let Json(got) = super::plan::executor_interval_api(State(state)).await;
    assert_eq!(got.minutes, 45);
}

fn state_with_security(name: &str, held: bool, allow_sell: bool) -> AppState {
    let state = state_at(&tmp(name));
    let conn = Connection::open(&state.db_path).unwrap();
    crate::securities::ensure(&conn).unwrap();
    conn.execute(
        "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
            category, subcategory, stock_type, exchange, currency, time_zone_id,
            allow_sell, position_quantity)
         VALUES (1, 'ACME', 'XX0000000000', 'Acme Corp', 'STK', 'Tech', 'Software', '',
            'COMMON', 'HEX', 'EUR', 'EET', ?1, ?2)",
        rusqlite::params![allow_sell as i64, if held { Some(10.0) } else { None }],
    )
    .unwrap();
    drop(conn);
    state
}

#[tokio::test]
async fn removing_a_flat_security_deletes_it_and_unknown_conids_are_refused() {
    let state = state_with_security("remove-flat", false, true);
    let (code, Json(body)) =
        super::securities::remove_api(State(state.clone()), axum::extract::Path(1))
            .await
            .expect("flat removal succeeds");
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body.status, "removed");
    let conn = Connection::open(&state.db_path).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM securities WHERE conid = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 0);

    let (code, _) = super::securities::remove_api(State(state), axum::extract::Path(999))
        .await
        .expect_err("unknown conid");
    assert_eq!(code, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removing_a_held_security_flags_an_exit_and_clears_the_executor_gate() {
    let state = state_with_security("remove-held", true, true);
    let conn = Connection::open(&state.db_path).unwrap();
    crate::settings::set(&conn, crate::executor::LAST_RUN, "99999999999").unwrap();
    drop(conn);
    let (code, Json(body)) =
        super::securities::remove_api(State(state.clone()), axum::extract::Path(1))
            .await
            .expect("held sellable security starts its exit");
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body.status, "exiting");
    let conn = Connection::open(&state.db_path).unwrap();
    let exiting: i64 = conn
        .query_row("SELECT exiting FROM securities WHERE conid = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(exiting, 1);
    // The gate is cleared the way the executor reads it: a value that no
    // longer parses as a timestamp.
    let last_run =
        crate::settings::get(&conn, crate::executor::LAST_RUN).and_then(|v| v.parse::<i64>().ok());
    assert!(last_run.is_none(), "the executor gate was not cleared");
}

#[tokio::test]
async fn removing_a_held_no_sell_security_is_refused() {
    let state = state_with_security("remove-nosell", true, false);
    let (code, Json(body)) =
        super::securities::remove_api(State(state.clone()), axum::extract::Path(1))
            .await
            .expect_err("held no-sell security is refused");
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("sells are disabled"));
    let conn = Connection::open(&state.db_path).unwrap();
    let exiting: i64 = conn
        .query_row("SELECT exiting FROM securities WHERE conid = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(exiting, 0, "nothing was flagged");
}
