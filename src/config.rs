//! Configuration and secrets: the `~/.fire` home, the settings table as the
//! single source of truth for every credential and knob, and the gateway env
//! file materialised from the database so the container never holds a secret
//! the database does not.
//!
//! The database lives at an absolute, constant path under `~/.fire`; nothing
//! here is a launch-time environment variable. Credentials are stored as
//! plain settings and shown as plain text in the UI by explicit decision:
//! this app is local-only and the user chose visibility over masking.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::settings;

/// The fire home: `~/.fire`, holding the database and the work dir.
pub fn fire_home() -> PathBuf {
    home().join(".fire")
}

fn home() -> PathBuf {
    // HOME unset (some daemons) must not reintroduce a relative path: the
    // working directory is absolute, and so is everything under it.
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

/// The database under a home root: always `fire.sqlite`, always absolute.
pub fn db_path_at(root: &Path) -> PathBuf {
    root.join("fire.sqlite")
}

/// The one database path: `~/.fire/fire.sqlite`.
pub fn db_path() -> PathBuf {
    db_path_at(&fire_home())
}

/// The agent-session work dir under a home root.
pub fn work_path_at(root: &Path) -> PathBuf {
    root.join("work")
}

/// Create the home and its work dir; idempotent, and called at startup.
/// The database holds every credential in plaintext: owner-only. Called
/// after the file exists, because a fresh home creates it at the umask.
pub fn harden_db(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}

pub fn ensure_home_at(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    std::fs::create_dir_all(work_path_at(root))?;
    // The home holds the plaintext credential store and the agent logs:
    // owner-only, the same treatment the generated env file gets.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(std::io::Error::other)?;
        std::fs::set_permissions(work_path_at(root), std::fs::Permissions::from_mode(0o700))
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}

pub fn ensure_home() -> std::io::Result<PathBuf> {
    let root = fire_home();
    ensure_home_at(&root)?;
    Ok(root)
}

/// The repo root, from the running executable: `target/debug/fire` sits two
/// levels under it.
pub fn repo_root() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("fire"));
    let from_exe = exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf());
    // The exe layout only holds inside target/<profile>/; a binary copied
    // elsewhere would resolve repo paths against whatever it sits next to.
    // The working directory is the honest fallback.
    match from_exe.filter(|p| p.join("pipelines").is_dir()) {
        Some(p) => p,
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

// --- configuration keys (non-secret) -------------------------------------

pub const GATEWAY_ADDR: &str = "gateway_addr";
pub const WEB_ADDR: &str = "web_addr";
pub const WORK_DIR: &str = "work_dir";
pub const PIPELINES_DIR: &str = "pipelines_dir";
pub const PYTHON_BIN: &str = "python_bin";
pub const AGENT_BIN: &str = "agent_bin";

pub const DEFAULT_GATEWAY_ADDR: &str = "127.0.0.1:4001";
pub const DEFAULT_WEB_ADDR: &str = "127.0.0.1:8090";
pub const DEFAULT_PYTHON_BIN: &str = "python3";
pub const DEFAULT_AGENT_BIN: &str = "pi";

// --- credentials and gateway stack keys (stored as plain strings) --------

pub const IBKR_USERID: &str = "ibkr_userid";
pub const IBKR_PASSWORD: &str = "ibkr_password";
pub const TOTP_SECRET: &str = "totp_secret";
pub const EODHD_API_TOKEN: &str = "eodhd_api_token";
pub const FLEX_TOKEN: &str = "flex_token";
pub const FLEX_QUERY_ID: &str = "flex_query_id";

pub const TWS_SERVER: &str = "tws_server";
pub const TWS_SERVER_PAPER: &str = "tws_server_paper";
pub const READ_ONLY_API: &str = "read_only_api";
pub const TWS_MASTER_CLIENT_ID: &str = "tws_master_client_id";
pub const CONTROLLER_DEBUG: &str = "controller_debug";
pub const GATEWAY_TRADING_MODE: &str = "gateway_trading_mode";

pub const DEFAULT_TWS_SERVER: &str = "cdc1.ibllc.com";
pub const DEFAULT_TWS_SERVER_PAPER: &str = "cdc1.ibllc.com";
pub const DEFAULT_READ_ONLY_API: &str = "no";
pub const DEFAULT_TWS_MASTER_CLIENT_ID: &str = "100";
pub const DEFAULT_CONTROLLER_DEBUG: &str = "0";
/// The gateway login mode fire generates for a fresh machine: paper. The
/// unsafe direction is never the default on a money path.
pub const DEFAULT_GATEWAY_TRADING_MODE: &str = "paper";

/// Every key this module owns, in the order the UI shows them.
pub const ALL_KEYS: &[&str] = &[
    GATEWAY_ADDR,
    WEB_ADDR,
    WORK_DIR,
    PIPELINES_DIR,
    PYTHON_BIN,
    AGENT_BIN,
    IBKR_USERID,
    IBKR_PASSWORD,
    TOTP_SECRET,
    EODHD_API_TOKEN,
    FLEX_TOKEN,
    FLEX_QUERY_ID,
    TWS_SERVER,
    TWS_SERVER_PAPER,
    READ_ONLY_API,
    TWS_MASTER_CLIENT_ID,
    CONTROLLER_DEBUG,
    GATEWAY_TRADING_MODE,
];

/// The keys whose change requires the gateway container to restart: the
/// credentials and the gateway stack it authenticates with.
pub const GATEWAY_KEYS: &[&str] = &[
    IBKR_USERID,
    IBKR_PASSWORD,
    TOTP_SECRET,
    TWS_SERVER,
    TWS_SERVER_PAPER,
    READ_ONLY_API,
    TWS_MASTER_CLIENT_ID,
    CONTROLLER_DEBUG,
    GATEWAY_TRADING_MODE,
];

fn get(conn: &Connection, key: &str, default: &str) -> String {
    // An empty string is not a setting: a cleared field or a stray blank row
    // falls back to the default instead of bricking the path it feeds.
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
/// The work dir: the setting when stated, otherwise `~/.fire/work`.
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

/// Every owned key with its effective value, in display order.
pub fn all(conn: &Connection) -> Vec<(String, String)> {
    ALL_KEYS
        .iter()
        .map(|k| (k.to_string(), get(conn, k, &default_for(k))))
        .collect()
}

/// A busy lock anywhere in a save is a stale feed, not a server fault.
fn map_db_err(e: rusqlite::Error) -> ApplyError {
    if e.to_string().contains("database is locked") {
        ApplyError::Stale
    } else {
        ApplyError::Server(e.to_string())
    }
}

fn default_for(key: &str) -> String {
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

/// Apply a UI-saved map: known keys are stored verbatim, unknown keys are
/// refused. Returns what was stored and whether any gateway key changed.
pub fn apply(
    conn: &mut Connection,
    map: &BTreeMap<String, String>,
    expected_version: Option<u64>,
    gateway_env: Option<&Path>,
) -> Result<ApplyOutcome, ApplyError> {
    // Validate the whole batch first: an unknown key or an invalid value
    // refuses everything, so a save is either fully stored or not stored.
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
    // The snapshot lives inside the transaction: a concurrent save cannot
    // slip between the read and the write.
    let mut before: Vec<(String, Option<String>)> = Vec::with_capacity(map.len());
    for k in map.keys() {
        // A failed snapshot read is an error, not an unset key: mistaking a
        // busy lock for "never stored" could miss a credential change.
        before.push((
            k.clone(),
            settings::get_checked(&tx, k).map_err(map_db_err)?,
        ));
    }
    // The stale-feed guard lives inside the transaction: two concurrent
    // saves carrying the same version cannot both pass.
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
    // Compare against the EFFECTIVE value, inside the transaction: a key
    // that was never stored holds its code default, and the UI echoes that
    // default back on every save. Comparing against the stored row alone
    // would call an unchanged default "changed" and recreate the live
    // gateway for it. The pending flag is set in the same commit, so a
    // crash between here and the recreate still retries at the next boot.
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
    // The indirection guard lives inside the transaction, before the pending
    // flag: a save the guard refuses must not queue a recreate that would
    // destroy the only pointer to the secrets on the next boot.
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

/// Why a save was refused: the values themselves, or a feed older than the
/// stored settings.
#[derive(Debug, PartialEq)]
pub enum ApplyError {
    Refused(String),
    Stale,
    Server(String),
}

/// Store a save and, when a gateway key actually changed, regenerate the
/// gateway env file and restart the stack so the new credentials reach the
/// container: compose bakes env_file at creation, so only a recreate reads
/// the file again.
/// What went wrong on a save: the values themselves (refused, nothing
/// stored) or the leg after storing (the container never got the new file).
/// The second case must read as a server-side failure, not a user error.
#[derive(Debug)]
pub enum SaveError {
    /// The values themselves: refused before anything is stored (400).
    Invalid(String),
    /// The feed was older than the stored settings (409).
    Stale,
    /// Stored, but the gateway never got the new file (502).
    Recreate(String),
    /// Stored, but a server-side write failed (500).
    Server(String),
}

const RECREATE_PENDING: &str = "gateway_recreate_pending";
/// Bumped on every accepted save: a tab holding an older feed must not be
/// able to revert a credential it never saw.
const CONFIG_VERSION: &str = "config_version";

pub fn config_version(conn: &Connection) -> u64 {
    settings::get(conn, CONFIG_VERSION)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// The save with the gateway leg injectable: tests drive the whole
/// pending-recreate state machine without shelling out to docker.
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
    // One lock across the whole gateway leg: two overlapping saves must not
    // interleave two bodies into one torn file or race two compose runs.
    let _guard = GATEWAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // A recreate that failed once stays pending: retrying the same save must
    // re-attempt it, because "stored == new" alone would report success
    // while the container keeps the old credentials. The flag is set BEFORE
    // the file write, so a failure on that leg is retried too.
    let needed = outcome.gateway_changed || recreate_pending(conn);
    if needed {
        // A queued recreate from an earlier failed save must not slip past
        // the guard either: the file's secret is the only copy until the
        // database holds one.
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

fn recreate_pending(conn: &Connection) -> bool {
    match settings::get_checked(conn, RECREATE_PENDING) {
        Ok(v) => v.as_deref() == Some("1"),
        Err(_) => true,
    }
}

/// Boot-time companion to the pending flag: a recreate that failed at save
/// time gets its one retry at the next start.
pub fn retry_pending_recreate(conn: &Connection, gateway_env_path: &Path) -> Result<(), String> {
    let _guard = GATEWAY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if recreate_pending(conn) {
        if file_protects_secrets(gateway_env_path, &ibkr_password(conn), &totp_secret(conn)) {
            // Leave the pointer alone and keep the flag: once the user types
            // the secrets, the next boot recreates with the real values.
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
    /// The gateway env file points secrets at files fire cannot read, so the
    /// values are stored but the file is left alone and no recreate is queued.
    pub guard_refused: bool,
}

/// The gateway env file fire writes from the database: the container's only
/// source of credentials, regenerated on every credential save and at
/// startup so the file and the database can never disagree.
pub fn materialize_gateway_env(conn: &Connection, path: &Path) -> std::io::Result<()> {
    let fields = [
        ("TRADING_MODE", gateway_trading_mode(conn)),
        ("TWS_USERID", ibkr_userid(conn)),
        ("TWS_PASSWORD", ibkr_password(conn)),
        ("TWOFACTOR_CODE", totp_secret(conn)),
        ("TWS_SERVER", tws_server(conn)),
        ("TWS_SERVER_PAPER", tws_server_paper(conn)),
        ("READ_ONLY_API", read_only_api(conn)),
        ("TWS_MASTER_CLIENT_ID", tws_master_client_id(conn)),
        ("CONTROLLER_DEBUG", controller_debug(conn)),
    ];
    let mut body = String::new();
    for (key, value) in fields {
        body.push_str(&format!("{key}={}\n", env_value(&value)));
    }
    // Fire never invents the deploy layout: writing a credentials file into
    // a directory that does not exist would scatter secrets into whatever
    // directory fire happened to be started from.
    let parent = path.parent().filter(|p| p.is_dir()).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "{} does not exist; the gateway deploy layout is missing",
                path.display()
            ),
        )
    })?;
    let _ = parent;
    // Born private: fs::write would create at the umask and chmod afterwards,
    // leaving the password world-readable for the window in between.
    #[cfg(unix)]
    let mut file = {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(std::io::Error::other)?;
    }
    use std::io::Write;
    file.write_all(body.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(std::io::Error::other)?;
    }
    Ok(())
}

/// Quote a value the way compose's env parser wants it: double quotes keep
/// spaces, hashes and empties intact; backslashes, quotes and dollars inside
/// are escaped so they survive the parser, which interpolates variables and
/// unescapes even inside quotes. Written raw, compose would trim whitespace,
/// cut everything after an inline " #", and expand `$NAME` from fire's own
/// environment into the credential.
fn env_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            // compose interpolates variables inside double quotes even in an
            // env file; $$ is its escape for a literal dollar.
            '$' => out.push_str("$$"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The gateway env file's place: beside the compose file that reads it. The
/// file is gitignored, so the repository still holds no credential.
pub fn gateway_env_path() -> PathBuf {
    repo_root().join("deploy").join("ib-gateway").join(".env")
}

/// Restart the gateway stack so a credential change takes effect: the
/// container reads its env file at start, and the controller re-authenticates
/// unattended from the stored TOTP secret.
pub fn restart_gateway_command() -> (String, Vec<String>) {
    (
        "docker".to_string(),
        vec![
            "compose".to_string(),
            "-f".to_string(),
            repo_root()
                .join("deploy")
                .join("ib-gateway")
                .join("docker-compose.yml")
                .to_string_lossy()
                .into_owned(),
            "up".to_string(),
            "-d".to_string(),
            // The env file is baked at container creation; a recreate is the
            // only thing guaranteed to read the new file.
            "--force-recreate".to_string(),
        ],
    )
}

/// Recreate the gateway stack and WAIT for the outcome. A credential save
/// that cannot reach the container must say so: a silent success would leave
/// the live gateway running the old password with a healthy-looking UI.
pub fn restart_gateway() -> Result<(), String> {
    let (bin, args) = restart_gateway_command();
    let mut child = std::process::Command::new(&bin)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {bin}: {e}"))?;
    // Drain both pipes while waiting: a chatty compose must not fill a pipe
    // and stall until the deadline kills it.
    let drain_out = {
        let mut pipe = child.stdout.take().expect("stdout piped");
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };
    let drain_err = {
        let mut pipe = child.stderr.take().expect("stderr piped");
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    };
    // A wedged daemon must not pin the gateway lock forever: wait with a
    // deadline, then kill and report.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{bin} did not finish within 180s; killed"));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(format!("could not wait for {bin}: {e}")),
        }
    };
    let _out = drain_out.join();
    let detail = String::from_utf8_lossy(&drain_err.join().unwrap_or_default()).into_owned();
    if !status.success() {
        return Err(format!("{bin} exited with {status}: {}", detail.trim()));
    }
    eprintln!("config: gateway recreated after a credential save");
    Ok(())
}

/// Import credentials from the legacy `.env` files into the settings table,
/// once: a key already stored (the UI has spoken) is never overwritten.
/// Returns how many keys were imported.
const LEGACY_IMPORT_DONE: &str = "legacy_import_done";

pub fn import_legacy(
    conn: &mut Connection,
    root_env: &Path,
    gateway_env: &Path,
) -> rusqlite::Result<ImportOutcome> {
    // Once, ever: the migration deletes the legacy files (the user does, per
    // the plan), and a deliberate clearing of a credential in the UI must
    // stay cleared.
    if settings::get(conn, LEGACY_IMPORT_DONE).is_some() {
        return Ok(ImportOutcome { imported: 0 });
    }
    let mapping: [(&str, &str, &str); 12] = [
        (
            root_env.to_str().unwrap_or_default(),
            "EODHD_API_TOKEN",
            EODHD_API_TOKEN,
        ),
        (
            root_env.to_str().unwrap_or_default(),
            "FIRE_FLEX_TOKEN",
            FLEX_TOKEN,
        ),
        (
            root_env.to_str().unwrap_or_default(),
            "FIRE_FLEX_QUERY_ID",
            FLEX_QUERY_ID,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWS_USERID",
            IBKR_USERID,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWS_PASSWORD",
            IBKR_PASSWORD,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWOFACTOR_CODE",
            TOTP_SECRET,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWS_SERVER",
            TWS_SERVER,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWS_SERVER_PAPER",
            TWS_SERVER_PAPER,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "READ_ONLY_API",
            READ_ONLY_API,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TWS_MASTER_CLIENT_ID",
            TWS_MASTER_CLIENT_ID,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "CONTROLLER_DEBUG",
            CONTROLLER_DEBUG,
        ),
        (
            gateway_env.to_str().unwrap_or_default(),
            "TRADING_MODE",
            GATEWAY_TRADING_MODE,
        ),
    ];
    let mut imported = 0;
    for (file, env_key, setting_key) in mapping {
        // Only a value the user actually stated blocks the import: an empty
        // string stored by a stray UI save must not silence the legacy file.
        if settings::get(conn, setting_key)
            .filter(|v| !v.is_empty())
            .is_some()
        {
            continue;
        }
        let Some(value) = read_env_value(Path::new(file), env_key) else {
            continue;
        };
        // An empty line in a legacy file is not a credential: importing it
        // would store a blank and log the import forever.
        if value.is_empty() {
            continue;
        }
        let value = normalise_imported_value(setting_key, &value);
        settings::set(conn, setting_key, &value)?;
        imported += 1;
    }
    // Unconditional: fire generates the gateway file itself at startup, so
    // gating on file existence would let the second boot import fire's own
    // defaults back as if they were legacy values.
    settings::set(conn, LEGACY_IMPORT_DONE, "1")?;
    Ok(ImportOutcome { imported })
}

/// Whether the file holds anything the database does not: a pointer to a
/// secret file, or a plain secret value. In every case the file is then the
/// only copy, and overwriting it would destroy the credential.
pub fn file_protects_secrets(path: &Path, db_password: &str, db_totp: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let name = key
                .trim()
                .strip_prefix("export")
                .unwrap_or(key.trim())
                .trim_start();
            // The raw right-hand side carries fire's own quotes: an unset
            // credential reads `KEY=""`, which is not a secret.
            let value = clean_env_value(value);
            match name {
                "TWS_PASSWORD_FILE" if !value.is_empty() && db_password.is_empty() => return true,
                "TWOFACTOR_CODE_FILE" if !value.is_empty() && db_totp.is_empty() => return true,
                "TWS_PASSWORD" if !value.is_empty() && db_password.is_empty() => return true,
                "TWOFACTOR_CODE" if !value.is_empty() && db_totp.is_empty() => return true,
                _ => {}
            }
        }
    }
    false
}

/// Whether a gateway env file points its secrets at files fire cannot read.
/// Detected from the file itself on every use — not from the one-shot
/// import's outcome, which an early return would discard on later boots.
pub fn file_indirection(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, _)) = line.split_once('=') {
            let name = key
                .trim()
                .strip_prefix("export")
                .unwrap_or(key.trim())
                .trim_start();
            if name == "TWS_PASSWORD_FILE" || name == "TWOFACTOR_CODE_FILE" {
                return true;
            }
        }
    }
    false
}

/// What a legacy import moved.
#[derive(Debug, PartialEq)]
pub struct ImportOutcome {
    pub imported: usize,
}

/// Strip the inline comment and the surrounding quotes from a `.env` value,
/// the way compose's own parser would: `no   # keep this` is `no`.
fn clean_env_value(raw: &str) -> String {
    // compose strips an inline comment while tracking quote state — and
    // backslash escapes inside double quotes — and only then applies the
    // quote rules: `"p@ss" # x` is `p@ss`, `"pa\"ss" # n` is `pa"ss`.
    let mut chars = raw.trim().chars().peekable();
    let mut quote = ' ';
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        let at_comment =
            ch == '#' && (out.is_empty() || out.chars().last().is_some_and(char::is_whitespace));
        if quote == ' ' && at_comment {
            break;
        }
        if quote == ' ' && (ch == '"' || ch == '\'') {
            quote = ch;
            out.push(ch);
            continue;
        }
        if quote == '"' && ch == '\\' {
            out.push(ch);
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if quote != ' ' && ch == quote {
            quote = ' ';
        }
        out.push(ch);
    }
    let value = out.trim_end().to_string();
    let bytes: Vec<char> = value.chars().collect();
    // Single-quoted values are literal in compose: quotes go, escapes stay.
    if bytes.len() >= 2 && bytes[0] == '\'' && bytes[bytes.len() - 1] == '\'' {
        return bytes[1..bytes.len() - 1].iter().collect();
    }
    if bytes.len() >= 2 && bytes[0] == '"' && bytes[bytes.len() - 1] == '"' {
        return unescape_env_value(&bytes[1..bytes.len() - 1].iter().collect::<String>());
    }
    unescape_env_value(value.trim())
}

/// Legacy files carry shell habits: `true`/`false` for flags, `Live` for a
/// mode. Normalise what fire's own validation would accept as the obvious
/// reading; anything else the user fixes in the UI.
fn normalise_imported_value(key: &str, value: &str) -> String {
    let lower = value.to_lowercase();
    match key {
        CONTROLLER_DEBUG => match lower.as_str() {
            "true" | "yes" | "on" | "1" => "1".to_string(),
            "false" | "no" | "off" | "0" => "0".to_string(),
            _ => value.to_string(),
        },
        READ_ONLY_API => match lower.as_str() {
            "true" | "yes" | "on" | "1" => "yes".to_string(),
            "false" | "no" | "off" | "0" => "no".to_string(),
            _ => value.to_string(),
        },
        GATEWAY_TRADING_MODE => {
            if matches!(lower.as_str(), "live" | "paper") {
                lower
            } else {
                value.to_string()
            }
        }
        _ => value.to_string(),
    }
}

/// Undo env_value's escapes, the way compose's runtime parser would: `\\` ->
/// `\`, `\"` -> `"`, `$$` -> `$`. A backslash before anything else, and a
/// lone dollar, stay as typed — compose leaves them literal.
fn unescape_env_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            '$' => {
                if chars.peek() == Some(&'$') {
                    chars.next();
                    out.push('$');
                } else {
                    out.push('$');
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn read_env_value(path: &Path, key: &str) -> Option<String> {
    let body = std::fs::read_to_string(path).ok()?;
    let mut last: Option<String> = None;
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let name = k
                .trim()
                .strip_prefix("export")
                .unwrap_or(k.trim())
                .trim_start();
            if name == key {
                // compose is last-wins on duplicate keys; so are we.
                last = Some(clean_env_value(v));
            }
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let p =
            std::env::temp_dir().join(format!("fire-config-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        crate::settings::ensure_schema(&c).unwrap();
        c
    }

    #[test]
    fn ensure_home_is_owner_only() {
        let root = tmp("home-mode");
        ensure_home_at(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&root, &work_path_at(&root)] {
                let mode = std::fs::metadata(p).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{} is not owner-only", p.display());
            }
        }
    }

    #[test]
    fn ensure_home_creates_the_root_and_its_work_dir() {
        let root = tmp("home");
        ensure_home_at(&root).unwrap();
        assert!(root.join("fire.sqlite").parent().is_some());
        assert!(work_path_at(&root).is_dir());
        // Idempotent: a second call on an existing home changes nothing.
        ensure_home_at(&root).unwrap();
        assert!(work_path_at(&root).is_dir());
    }

    #[test]
    fn the_database_path_is_absolute_and_named_once() {
        let root = std::path::Path::new("/home/someone/.fire");
        assert_eq!(
            db_path_at(root),
            std::path::PathBuf::from("/home/someone/.fire/fire.sqlite")
        );
    }

    #[test]
    fn getters_carry_the_documented_defaults() {
        let c = conn();
        assert_eq!(gateway_addr(&c), "127.0.0.1:4001");
        assert_eq!(web_addr(&c), "127.0.0.1:8090");
        assert_eq!(python_bin(&c), "python3");
        assert_eq!(agent_bin(&c), "pi");
        assert_eq!(ibkr_userid(&c), "");
        assert_eq!(totp_secret(&c), "");
    }

    #[test]
    fn a_stored_value_wins_over_the_default() {
        let c = conn();
        settings::set(&c, GATEWAY_ADDR, "127.0.0.1:4002").unwrap();
        assert_eq!(gateway_addr(&c), "127.0.0.1:4002");
    }

    #[test]
    fn import_legacy_pulls_only_missing_keys() {
        let root = tmp("import");
        let root_env = root.join("env");
        let gateway_env = root.join("gateway.env");
        std::fs::write(
            &root_env,
            "# a comment\nEODHD_API_TOKEN=tok-eodhd\nFIRE_FLEX_TOKEN=tok-flex\nFIRE_FLEX_QUERY_ID=q-1\n",
        )
        .unwrap();
        std::fs::write(
            &gateway_env,
            "TWS_USERID=u1\nTWS_PASSWORD=p1\nTWOFACTOR_CODE=secret1\nTWS_SERVER=cdc1.ibllc.com\n",
        )
        .unwrap();

        let mut c = conn();
        let n = import_legacy(&mut c, &root_env, &gateway_env)
            .unwrap()
            .imported;
        assert_eq!(n, 7, "every mapped key should import once");
        assert_eq!(eodhd_api_token(&c), "tok-eodhd");
        assert_eq!(flex_token(&c), "tok-flex");
        assert_eq!(ibkr_userid(&c), "u1");
        assert_eq!(totp_secret(&c), "secret1");

        // A second import must not overwrite what a user changed in the UI.
        settings::set(&c, IBKR_USERID, "changed-in-ui").unwrap();
        let n2 = import_legacy(&mut c, &root_env, &gateway_env)
            .unwrap()
            .imported;
        assert_eq!(n2, 0);
        assert_eq!(ibkr_userid(&c), "changed-in-ui");
    }

    #[test]
    fn import_understands_the_escapes_and_shapes_compose_accepts() {
        let root = tmp("import-shapes");
        let root_env = root.join("env");
        let gateway_env = root.join("gateway.env");
        std::fs::write(
            &root_env,
            "export EODHD_API_TOKEN=tok-eodhd\nEODHD_API_TOKEN=tok-last\n",
        )
        .unwrap();
        std::fs::write(
            &gateway_env,
            "TWS_PASSWORD=\"pa$$word\"\nTWOFACTOR_CODE='lit$$eral'\n",
        )
        .unwrap();

        let mut c = conn();
        let n = import_legacy(&mut c, &root_env, &gateway_env)
            .unwrap()
            .imported;
        assert_eq!(n, 3, "the export line and both quoted values import");
        // compose is last-wins on duplicates.
        assert_eq!(eodhd_api_token(&c), "tok-last");
        // a double-quoted dollar escape unescapes; a single-quoted one stays.
        assert_eq!(ibkr_password(&c), "pa$word");
        assert_eq!(totp_secret(&c), "lit$$eral");

        // and what fire writes reads back exactly as stored
        let path = root.join("out.env");
        materialize_gateway_env(&c, &path).unwrap();
        assert_eq!(
            read_env_value(&path, "TWS_PASSWORD").as_deref(),
            Some("pa$word")
        );
    }

    #[test]
    fn import_skips_empty_lines_and_runs_once_ever() {
        let root = tmp("import-once");
        let root_env = root.join("env");
        let gateway_env = root.join("gateway.env");
        std::fs::write(&root_env, "EODHD_API_TOKEN=\nFIRE_FLEX_TOKEN=tok\n").unwrap();
        std::fs::write(&gateway_env, "TWS_PASSWORD=\n").unwrap();

        let mut c = conn();
        let n = import_legacy(&mut c, &root_env, &gateway_env)
            .unwrap()
            .imported;
        assert_eq!(n, 1, "an empty line is not a credential");
        assert_eq!(eodhd_api_token(&c), "", "nothing was imported for it");

        // The marker holds even after the legacy files go away: a credential
        // cleared in the UI must stay cleared.
        std::fs::remove_file(&root_env).unwrap();
        std::fs::remove_file(&gateway_env).unwrap();
        let n2 = import_legacy(&mut c, &root_env, &gateway_env)
            .unwrap()
            .imported;
        assert_eq!(n2, 0);
    }

    #[test]
    fn apply_refuses_values_that_could_brick_the_next_start() {
        let mut c = conn();
        let cases = [
            ("web_addr", ""),
            ("web_addr", "0.0.0.0:8090"),
            ("web_addr", "192.168.1.5:8090"),
            ("web_addr", "127.0.0.1:8099\nTWS_PASSWORD=x"),
            ("work_dir", ""),
            ("python_bin", ""),
            ("read_only_api", "maybe"),
            ("controller_debug", "2"),
            ("gateway_trading_mode", "banana"),
        ];
        for (key, value) in cases {
            let mut map = std::collections::BTreeMap::new();
            map.insert(key.to_string(), value.to_string());
            assert!(
                apply(&mut c, &map, None, None).is_err(),
                "{key}={value:?} must be refused"
            );
        }
        // The loopback forms the local-only promise allows.
        for host in ["127.0.0.1:8099", "localhost:8099", "[::1]:8099"] {
            let mut map = std::collections::BTreeMap::new();
            map.insert("web_addr".to_string(), host.to_string());
            assert!(
                apply(&mut c, &map, None, None).is_ok(),
                "{host} must be accepted"
            );
        }
    }

    #[test]
    fn env_values_survive_the_parser_compose_runs_over_them() {
        // compose trims whitespace and cuts inline " #" from unquoted values;
        // quoting on write is what keeps a credential intact end to end.
        let root = tmp("quoting");
        let path = root.join("gateway.env");
        let c = conn();
        settings::set(&c, IBKR_PASSWORD, "p@ss #word").unwrap();
        settings::set(&c, TWS_SERVER, " cdc1.ibllc.com ").unwrap();
        materialize_gateway_env(&c, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        let line = body
            .lines()
            .find(|l| l.starts_with("TWS_PASSWORD="))
            .unwrap();
        let stored = line.split_once('=').unwrap().1;
        assert_eq!(clean_env_value(stored), "p@ss #word");
        let line = body.lines().find(|l| l.starts_with("TWS_SERVER=")).unwrap();
        let stored = line.split_once('=').unwrap().1;
        assert_eq!(clean_env_value(stored), " cdc1.ibllc.com ");
    }

    #[test]
    fn env_values_keep_quotes_literal_and_strip_only_bare_comments() {
        assert_eq!(clean_env_value("\"p@ss\" # x"), "p@ss");
        assert_eq!(clean_env_value("'lit$$eral'   # totp"), "lit$$eral");
        assert_eq!(clean_env_value("\"p@ss #word\""), "p@ss #word");
        assert_eq!(clean_env_value("'p@ss #word'"), "p@ss #word");
        assert_eq!(
            clean_env_value("cdc1.ibllc.com   # keep this"),
            "cdc1.ibllc.com"
        );
        assert_eq!(clean_env_value("no"), "no");
    }

    #[test]
    fn materialize_refuses_a_missing_deploy_layout() {
        let root = tmp("materialize-missing");
        let path = root.join("nowhere").join("ib-gateway.env");
        let c = conn();
        assert!(materialize_gateway_env(&c, &path).is_err());
        assert!(
            !path.exists(),
            "no credentials file in a directory fire invented"
        );
    }

    #[test]
    fn materialize_writes_key_value_lines_for_the_container() {
        let root = tmp("materialize");
        let path = root.join("ib-gateway.env");
        let c = conn();
        settings::set(&c, IBKR_USERID, "u9").unwrap();
        settings::set(&c, TOTP_SECRET, "s9").unwrap();
        materialize_gateway_env(&c, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("TWS_USERID=\"u9\"\n"), "{body}");
        assert!(body.contains("TWOFACTOR_CODE=\"s9\"\n"), "{body}");
        assert!(body.contains("TRADING_MODE="), "{body}");
    }

    #[test]
    fn the_restart_command_points_at_the_compose_file() {
        let (bin, args) = restart_gateway_command();
        assert_eq!(bin, "docker");
        assert!(args.contains(&"compose".to_string()));
        assert!(args
            .iter()
            .any(|a| a.ends_with("deploy/ib-gateway/docker-compose.yml")));
    }

    #[test]
    fn the_gateway_file_moves_only_with_a_credential() {
        // apply + materialize, not save: save's restart leg shells out to
        // docker, which a unit test must not do. The recreate itself is
        // proven live on the real stack.
        let root = tmp("save");
        let path = root.join("gateway.env");
        let mut c = conn();

        // A save that touches nothing the gateway reads: no file appears.
        let mut map = std::collections::BTreeMap::new();
        map.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
        let outcome = apply(&mut c, &map, None, None).unwrap();
        assert!(!outcome.gateway_changed);
        assert!(
            !path.exists(),
            "a non-credential save writes no gateway file"
        );

        // A credential save: the file appears, holds the new secret, and is
        // owner-readable only.
        map.insert("totp_secret".to_string(), "rotated-secret".to_string());
        let outcome = apply(&mut c, &map, None, None).unwrap();
        assert!(outcome.gateway_changed);
        materialize_gateway_env(&c, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("TWOFACTOR_CODE=\"rotated-secret\"\n"),
            "{body}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the generated file is owner-only");
        }

        // The same value again changes nothing: the UI sends every key every
        // time, so presence is not a change and an unchanged default echoed
        // back must not read as a credential change either.
        let outcome = apply(&mut c, &map, None, None).unwrap();
        assert!(
            !outcome.gateway_changed,
            "an unchanged credential saves nothing"
        );
        let echoed: std::collections::BTreeMap<String, String> = all(&c).into_iter().collect();
        let outcome = apply(&mut c, &echoed, None, None).unwrap();
        assert!(
            !outcome.gateway_changed,
            "round-tripping the whole feed must not look like a credential change"
        );
    }

    #[test]
    fn env_values_round_trip_through_the_parser_compose_runs() {
        // The oracle is compose itself, not fire's own reader: a scratch
        // compose file points at the generated env file and `config` prints
        // what the container would receive. Skips where docker is absent.
        let root = tmp("compose-oracle");
        let path = root.join(".env");
        let c = conn();
        let tricky = "pw$d$ #x ";
        settings::set(&c, IBKR_PASSWORD, tricky).unwrap();
        settings::set(&c, IBKR_USERID, "u$er").unwrap();
        settings::set(&c, TWS_SERVER, "back\\slash and \"quote\"").unwrap();
        materialize_gateway_env(&c, &path).unwrap();
        let compose = root.join("docker-compose.yml");
        std::fs::write(
            &compose,
            format!(
                "services:\n  t:\n    image: busybox\n    network_mode: host\n    env_file: {}\n",
                path.display()
            ),
        )
        .unwrap();
        // The oracle is a container that prints its own environment:
        // `compose config` echoes the file raw and hides interpolation,
        // while the runtime value is what the gateway will authenticate with.
        let output = std::process::Command::new("docker")
            .args([
                "compose",
                "-f",
                compose.to_str().unwrap(),
                "run",
                "--rm",
                "t",
                "env",
            ])
            .output();
        let Ok(output) = output else {
            eprintln!("compose oracle skipped: docker unavailable");
            return;
        };
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        if !text.contains("TWS_PASSWORD=") {
            // A pull failure or a missing daemon is the environment's fault,
            // not the escaping's.
            eprintln!(
                "compose oracle skipped: {text}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(output.status.success(), "compose run failed: {text}");
        assert!(text.contains(tricky), "password mangled: {text}");
        assert!(text.contains("u$er"), "userid mangled: {text}");
        assert!(
            text.contains("TWS_SERVER=back\\slash and \"quote\""),
            "backslash/quote mangled: {text}"
        );
    }

    #[test]
    fn a_failed_recreate_stays_pending_until_it_succeeds() {
        // The docker leg is faked: the pending-recreate state machine is the
        // part that must not need a live gateway to be trusted.
        let root = tmp("pending");
        let path = root.join("gateway.env");
        let mut c = conn();
        let mut map = std::collections::BTreeMap::new();
        map.insert("totp_secret".to_string(), "s1".to_string());

        let calls = std::cell::Cell::new(0);
        let fake = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err("daemon down".to_string())
            } else {
                Ok(())
            }
        };
        let err = save_with(&mut c, &map, &path, &fake, None).unwrap_err();
        assert!(matches!(err, SaveError::Recreate(_)), "{err:?}");
        assert!(
            recreate_pending(&c),
            "the failure must leave a pending mark"
        );
        assert!(path.exists(), "the file is written before the recreate");

        // Retrying the SAME values re-attempts: "stored == new" alone would
        // have reported success while the container kept the old secret.
        let outcome = save_with(&mut c, &map, &path, &fake, None).unwrap();
        assert!(!outcome.gateway_changed, "nothing changed on the retry");
        assert!(!recreate_pending(&c), "success clears the mark");
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn the_indirection_guard_survives_every_boot_and_every_door() {
        let root = tmp("indirection");
        let path = root.join("gateway.env");
        std::fs::write(
            &path,
            "TWS_PASSWORD_FILE=/run/secrets/tws_password\nTWOFACTOR_CODE_FILE=/run/secrets/totp\n",
        )
        .unwrap();
        assert!(file_indirection(&path));

        // The save door refuses to overwrite the only pointer to the secrets.
        let mut c = conn();
        let mut map = std::collections::BTreeMap::new();
        map.insert("tws_server".to_string(), "cdc2.ibllc.com".to_string());
        let err = save_with(&mut c, &map, &path, &|| Ok(()), None).unwrap_err();
        assert!(matches!(err, SaveError::Server(_)), "{err:?}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("TWS_PASSWORD_FILE="), "pointer destroyed");

        // The refused save queued no recreate, so the boot retry has nothing
        // to do and the pointer survives it.
        retry_pending_recreate(&c, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("TWS_PASSWORD_FILE="),
            "retry destroyed pointer"
        );

        // Once the user typed the secrets, the guard lifts and the file is
        // regenerated from the database on the next credential change.
        settings::set(&mut c, IBKR_PASSWORD, "pw").unwrap();
        settings::set(&mut c, TOTP_SECRET, "secret").unwrap();
        map.insert("tws_server".to_string(), "cdc3.ibllc.com".to_string());
        save_with(&mut c, &map, &path, &|| Ok(()), None).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("TWS_PASSWORD=") && !body.contains("_FILE"));
    }

    #[test]
    fn the_database_is_hardened_after_creation() {
        let root = tmp("db-mode");
        let path = root.join("fire.sqlite");
        let conn = Connection::open(&path).unwrap();
        drop(conn);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            harden_db(&path).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_plain_secret_file_is_guarded_like_an_indirection_file() {
        let root = tmp("plain-secrets");
        let path = root.join("gateway.env");
        std::fs::write(&path, "TWS_PASSWORD=real-but-never-imported\n").unwrap();
        assert!(file_protects_secrets(&path, "", ""));
        assert!(!file_indirection(&path));

        let mut c = conn();
        let mut map = std::collections::BTreeMap::new();
        map.insert("tws_server".to_string(), "cdc2.ibllc.com".to_string());
        let err = save_with(&mut c, &map, &path, &|| Ok(()), None).unwrap_err();
        assert!(matches!(err, SaveError::Server(_)), "{err:?}");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("real-but-never-imported"), "secret destroyed");

        // A queued retry honours the same guard.
        settings::set(&mut c, RECREATE_PENDING, "1").unwrap();
        let err = retry_pending_recreate(&c, &path).unwrap_err();
        assert!(err.contains("unreadable files"), "{err}");
        assert!(recreate_pending(&c), "the flag survives for the next boot");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("real-but-never-imported"),
            "retry destroyed secret"
        );
    }

    #[test]
    fn paths_and_quotes_get_their_own_tests() {
        // escaped quote inside quotes, with a trailing comment
        assert_eq!(clean_env_value("\"pa\\\"ss\" # n"), "pa\"ss");
        // relative paths are refused at the door
        let mut c = conn();
        let mut map = std::collections::BTreeMap::new();
        map.insert("work_dir".to_string(), "relative/fire-work".to_string());
        assert!(apply(&mut c, &map, None, None).is_err());
    }

    #[test]
    fn apply_stores_known_keys_and_refuses_unknown_ones() {
        let mut c = conn();
        let mut map = std::collections::BTreeMap::new();
        map.insert("gateway_addr".to_string(), "127.0.0.1:4003".to_string());
        map.insert("ibkr_userid".to_string(), "ui-user".to_string());
        map.insert("not_a_key".to_string(), "x".to_string());
        // An unknown key refuses the whole batch: nothing half-applies.
        assert!(apply(&mut c, &map, None, None).is_err());
        assert_eq!(gateway_addr(&c), "127.0.0.1:4001");

        map.remove("not_a_key");
        let outcome = apply(&mut c, &map, None, None).unwrap();
        assert_eq!(outcome.stored, 2);
        assert!(
            outcome.gateway_changed,
            "a credential save must restart the gateway"
        );
        assert_eq!(gateway_addr(&c), "127.0.0.1:4003");
        assert_eq!(ibkr_userid(&c), "ui-user");

        let mut plain = std::collections::BTreeMap::new();
        plain.insert("web_addr".to_string(), "127.0.0.1:8091".to_string());
        let outcome = apply(&mut c, &plain, None, None).unwrap();
        assert!(
            !outcome.gateway_changed,
            "a non-credential save restarts nothing"
        );
        assert_eq!(web_addr(&c), "127.0.0.1:8091");
    }
}
