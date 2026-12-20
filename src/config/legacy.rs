use super::keys::*;
use crate::settings;
use rusqlite::Connection;
use std::path::Path;
const LEGACY_IMPORT_DONE: &str = "legacy_import_done";

pub fn import_legacy(
    conn: &mut Connection,
    root_env: &Path,
    gateway_env: &Path,
) -> rusqlite::Result<ImportOutcome> {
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
        if settings::get(conn, setting_key)
            .filter(|v| !v.is_empty())
            .is_some()
        {
            continue;
        }
        let Some(value) = read_env_value(Path::new(file), env_key) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let value = normalise_imported_value(setting_key, &value);
        settings::set(conn, setting_key, &value)?;
        imported += 1;
    }
    settings::set(conn, LEGACY_IMPORT_DONE, "1")?;
    Ok(ImportOutcome { imported })
}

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

#[derive(Debug, PartialEq)]
pub struct ImportOutcome {
    pub imported: usize,
}

pub(crate) fn clean_env_value(raw: &str) -> String {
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
    if bytes.len() >= 2 && bytes[0] == '\'' && bytes[bytes.len() - 1] == '\'' {
        return bytes[1..bytes.len() - 1].iter().collect();
    }
    if bytes.len() >= 2 && bytes[0] == '"' && bytes[bytes.len() - 1] == '"' {
        return unescape_env_value(&bytes[1..bytes.len() - 1].iter().collect::<String>());
    }
    unescape_env_value(value.trim())
}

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

pub(crate) fn read_env_value(path: &Path, key: &str) -> Option<String> {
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
                last = Some(clean_env_value(v));
            }
        }
    }
    last
}
