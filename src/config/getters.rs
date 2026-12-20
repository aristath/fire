use super::apply::ApplyError;
use super::keys::*;
use super::paths::*;
use crate::settings;
use rusqlite::Connection;
use std::path::PathBuf;
fn get(conn: &Connection, key: &str, default: &str) -> String {
    match settings::get(conn, key) {
        Some(v) if !v.is_empty() => v,
        _ => default.to_string(),
    }
}

pub fn gateway_addr(conn: &Connection) -> String {
    get(conn, GATEWAY_ADDR, DEFAULT_GATEWAY_ADDR)
}
pub fn web_addr(conn: &Connection) -> String {
    get(conn, WEB_ADDR, DEFAULT_WEB_ADDR)
}
pub fn work_dir(conn: &Connection) -> String {
    get(
        conn,
        WORK_DIR,
        &work_path_at(&fire_home()).to_string_lossy(),
    )
}
pub fn pipelines_dir(conn: &Connection) -> PathBuf {
    match settings::get(conn, PIPELINES_DIR).filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => repo_root().join("pipelines"),
    }
}
pub fn python_bin(conn: &Connection) -> String {
    get(conn, PYTHON_BIN, DEFAULT_PYTHON_BIN)
}
pub fn agent_bin(conn: &Connection) -> String {
    get(conn, AGENT_BIN, DEFAULT_AGENT_BIN)
}

pub fn ibkr_userid(conn: &Connection) -> String {
    get(conn, IBKR_USERID, "")
}
pub fn ibkr_password(conn: &Connection) -> String {
    get(conn, IBKR_PASSWORD, "")
}
pub fn totp_secret(conn: &Connection) -> String {
    get(conn, TOTP_SECRET, "")
}
pub fn eodhd_api_token(conn: &Connection) -> String {
    get(conn, EODHD_API_TOKEN, "")
}
pub fn flex_token(conn: &Connection) -> String {
    get(conn, FLEX_TOKEN, "")
}
pub fn flex_query_id(conn: &Connection) -> String {
    get(conn, FLEX_QUERY_ID, "")
}
pub fn tws_server(conn: &Connection) -> String {
    get(conn, TWS_SERVER, DEFAULT_TWS_SERVER)
}
pub fn tws_server_paper(conn: &Connection) -> String {
    get(conn, TWS_SERVER_PAPER, DEFAULT_TWS_SERVER_PAPER)
}
pub fn read_only_api(conn: &Connection) -> String {
    get(conn, READ_ONLY_API, DEFAULT_READ_ONLY_API)
}
pub fn tws_master_client_id(conn: &Connection) -> String {
    get(conn, TWS_MASTER_CLIENT_ID, DEFAULT_TWS_MASTER_CLIENT_ID)
}
pub fn controller_debug(conn: &Connection) -> String {
    get(conn, CONTROLLER_DEBUG, DEFAULT_CONTROLLER_DEBUG)
}
pub fn gateway_trading_mode(conn: &Connection) -> String {
    get(conn, GATEWAY_TRADING_MODE, DEFAULT_GATEWAY_TRADING_MODE)
}

pub fn all(conn: &Connection) -> Vec<(String, String)> {
    ALL_KEYS
        .iter()
        .map(|k| (k.to_string(), get(conn, k, &default_for(k))))
        .collect()
}

pub fn map_db_err(e: rusqlite::Error) -> ApplyError {
    if e.to_string().contains("database is locked") {
        ApplyError::Stale
    } else {
        ApplyError::Server(e.to_string())
    }
}

pub fn default_for(key: &str) -> String {
    match key {
        GATEWAY_ADDR => DEFAULT_GATEWAY_ADDR.to_string(),
        WEB_ADDR => DEFAULT_WEB_ADDR.to_string(),
        WORK_DIR => work_path_at(&fire_home()).to_string_lossy().into_owned(),
        PIPELINES_DIR => repo_root().join("pipelines").to_string_lossy().into_owned(),
        PYTHON_BIN => DEFAULT_PYTHON_BIN.to_string(),
        AGENT_BIN => DEFAULT_AGENT_BIN.to_string(),
        TWS_SERVER => DEFAULT_TWS_SERVER.to_string(),
        TWS_SERVER_PAPER => DEFAULT_TWS_SERVER_PAPER.to_string(),
        READ_ONLY_API => DEFAULT_READ_ONLY_API.to_string(),
        TWS_MASTER_CLIENT_ID => DEFAULT_TWS_MASTER_CLIENT_ID.to_string(),
        CONTROLLER_DEBUG => DEFAULT_CONTROLLER_DEBUG.to_string(),
        GATEWAY_TRADING_MODE => DEFAULT_GATEWAY_TRADING_MODE.to_string(),
        _ => String::new(),
    }
}
