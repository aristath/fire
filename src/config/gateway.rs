use super::getters::*;
use super::paths::*;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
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

fn env_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("$$"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

pub fn gateway_env_path() -> PathBuf {
    repo_root().join("deploy").join("ib-gateway").join(".env")
}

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
            "--force-recreate".to_string(),
        ],
    )
}

pub fn restart_gateway() -> Result<(), String> {
    let (bin, args) = restart_gateway_command();
    let mut child = std::process::Command::new(&bin)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {bin}: {e}"))?;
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
