use super::gateway::*;
use super::getters::*;
use super::keys::*;
use super::legacy::file_protects_secrets;
use crate::settings;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::path::Path;
pub fn apply(
    conn: &mut Connection,
    map: &BTreeMap<String, String>,
    expected_version: Option<u64>,
    gateway_env: Option<&Path>,
) -> Result<ApplyOutcome, ApplyError> {
    for (key, value) in map {
        if !ALL_KEYS.contains(&key.as_str()) {
            return Err(ApplyError::Refused(format!(
                "unknown configuration key: {key}"
            )));
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(ApplyError::Refused(format!(
                "value for {key} must be a single line"
            )));
        }
        match key.as_str() {
            GATEWAY_ADDR | WEB_ADDR => {
                let (host, _port) = value
                    .rsplit_once(':')
                    .filter(|(h, p)| !h.is_empty() && p.parse::<u16>().is_ok_and(|n| n != 0))
                    .ok_or_else(|| {
                        ApplyError::Refused(format!(
                            "{key} must be host:port with a real port, got {value:?}"
                        ))
                    })?;
                let host = host.trim_matches(|c| c == '[' || c == ']');
                let loopback = host == "localhost"
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback());
                if key == WEB_ADDR && !loopback {
                    return Err(ApplyError::Refused(format!(
                        "the web address serves every credential in plain text and must \
                         stay on the loopback interface, got {host:?}"
                    )));
                }
            }
            WORK_DIR | PIPELINES_DIR => {
                if !value.starts_with('/') {
                    return Err(ApplyError::Refused(format!(
                        "{key} must be an absolute path, got {value:?}"
                    )));
                }
            }
            PYTHON_BIN | AGENT_BIN => {
                if value.is_empty() {
                    return Err(ApplyError::Refused(format!("{key} must not be empty")));
                }
            }
            READ_ONLY_API if !matches!(value.as_str(), "yes" | "no") => {
                return Err(ApplyError::Refused(format!(
                    "read-only API must be yes or no, got {value:?}"
                )));
            }
            CONTROLLER_DEBUG if !matches!(value.as_str(), "0" | "1") => {
                return Err(ApplyError::Refused(format!(
                    "controller debug must be 0 or 1, got {value:?}"
                )));
            }
            GATEWAY_TRADING_MODE if !matches!(value.as_str(), "live" | "paper") => {
                return Err(ApplyError::Refused(format!(
                    "gateway trading mode must be live or paper, got {value:?}"
                )));
            }
            _ => {}
        }
    }
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| ApplyError::Server(e.to_string()))?;
    let mut before: Vec<(String, Option<String>)> = Vec::with_capacity(map.len());
    for k in map.keys() {
        before.push((
            k.clone(),
            settings::get_checked(&tx, k).map_err(map_db_err)?,
        ));
    }
    let current_version: u64 = settings::get(&tx, CONFIG_VERSION)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if let Some(expected) = expected_version {
        if expected != current_version {
            return Err(ApplyError::Stale);
        }
    }
    let version: u64 = settings::get(&tx, CONFIG_VERSION)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        + 1;
    let mut stored = 0;
    for (key, value) in map {
        settings::set(&tx, key, value).map_err(map_db_err)?;
        stored += 1;
    }
    settings::set(&tx, CONFIG_VERSION, &version.to_string()).map_err(map_db_err)?;
    let mut gateway_changed = false;
    let pending = settings::get(&tx, RECREATE_PENDING).as_deref() == Some("1");
    for (key, value) in map {
        let old = before
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default_for(key));
        let new = if value.is_empty() {
            default_for(key)
        } else {
            value.clone()
        };
        if GATEWAY_KEYS.contains(&key.as_str()) && old != new {
            gateway_changed = true;
        }
    }
    let guard_refused = gateway_changed
        && gateway_env
            .map(|p| file_protects_secrets(p, &ibkr_password(&tx), &totp_secret(&tx)))
            .unwrap_or(false);
    if (gateway_changed || pending) && !guard_refused {
        settings::set(&tx, RECREATE_PENDING, "1").map_err(map_db_err)?;
    }
    tx.commit().map_err(map_db_err)?;
    Ok(ApplyOutcome {
        stored,
        gateway_changed,
        guard_refused,
    })
}

#[derive(Debug, PartialEq)]
pub enum ApplyError {
    Refused(String),
    Stale,
    Server(String),
}

#[derive(Debug)]
pub enum SaveError {
    Invalid(String),
    Stale,
    Recreate(String),
    Server(String),
}

pub(crate) const RECREATE_PENDING: &str = "gateway_recreate_pending";
const CONFIG_VERSION: &str = "config_version";

pub fn config_version(conn: &Connection) -> u64 {
    settings::get(conn, CONFIG_VERSION)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

static GATEWAY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn save_with(
    conn: &mut Connection,
    map: &BTreeMap<String, String>,
    gateway_env_path: &Path,
    restart: &dyn Fn() -> Result<(), String>,
    expected_version: Option<u64>,
) -> Result<ApplyOutcome, SaveError> {
    let outcome =
        apply(conn, map, expected_version, Some(gateway_env_path)).map_err(|e| match e {
            ApplyError::Refused(m) => SaveError::Invalid(m),
            ApplyError::Stale => SaveError::Stale,
            ApplyError::Server(m) => SaveError::Server(m),
        })?;
    if outcome.guard_refused {
        return Err(SaveError::Server(
            "the gateway env file points secrets at unreadable files — \
             enter the values in the settings UI first"
                .to_string(),
        ));
    }
    let _guard = GATEWAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let needed = outcome.gateway_changed || recreate_pending(conn);
    if needed {
        if file_protects_secrets(gateway_env_path, &ibkr_password(conn), &totp_secret(conn)) {
            return Err(SaveError::Server(
                "the gateway env file holds secrets the database does not — \
                 enter them in the settings UI first"
                    .to_string(),
            ));
        }
        settings::set(conn, RECREATE_PENDING, "1").map_err(|e| SaveError::Server(e.to_string()))?;
        materialize_gateway_env(conn, gateway_env_path)
            .map_err(|e| SaveError::Server(format!("could not write the gateway env file: {e}")))?;
        if let Err(e) = restart() {
            return Err(SaveError::Recreate(format!(
                "settings stored, but the gateway recreate failed: {e} \
                 — the container still holds the old credentials until it starts again"
            )));
        }
        settings::set(conn, RECREATE_PENDING, "0").map_err(|e| SaveError::Server(e.to_string()))?;
    }
    Ok(outcome)
}

pub(crate) fn recreate_pending(conn: &Connection) -> bool {
    match settings::get_checked(conn, RECREATE_PENDING) {
        Ok(v) => v.as_deref() == Some("1"),
        Err(_) => true,
    }
}

pub fn retry_pending_recreate(conn: &Connection, gateway_env_path: &Path) -> Result<(), String> {
    let _guard = GATEWAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if recreate_pending(conn) {
        if file_protects_secrets(gateway_env_path, &ibkr_password(conn), &totp_secret(conn)) {
            return Err("the gateway env file points secrets at unreadable files — \
                 enter the values in the settings UI first"
                .to_string());
        }
        materialize_gateway_env(conn, gateway_env_path)
            .map_err(|e| format!("could not write the gateway env file: {e}"))?;
        restart_gateway()?;
        settings::set(conn, RECREATE_PENDING, "0").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApplyOutcome {
    pub stored: usize,
    pub gateway_changed: bool,
    pub guard_refused: bool,
}
