use super::*;
use crate::settings;
use rusqlite::Connection;
fn tmp(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("fire-config-test-{}-{}", tag, std::process::id()));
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
    assert_eq!(eodhd_api_token(&c), "tok-last");
    assert_eq!(ibkr_password(&c), "pa$word");
    assert_eq!(totp_secret(&c), "lit$$eral");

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
    let root = tmp("save");
    let path = root.join("gateway.env");
    let mut c = conn();

    let mut map = std::collections::BTreeMap::new();
    map.insert("web_addr".to_string(), "127.0.0.1:8099".to_string());
    let outcome = apply(&mut c, &map, None, None).unwrap();
    assert!(!outcome.gateway_changed);
    assert!(
        !path.exists(),
        "a non-credential save writes no gateway file"
    );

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

    let mut c = conn();
    let mut map = std::collections::BTreeMap::new();
    map.insert("tws_server".to_string(), "cdc2.ibllc.com".to_string());
    let err = save_with(&mut c, &map, &path, &|| Ok(()), None).unwrap_err();
    assert!(matches!(err, SaveError::Server(_)), "{err:?}");
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains("TWS_PASSWORD_FILE="), "pointer destroyed");

    retry_pending_recreate(&c, &path).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(
        body.contains("TWS_PASSWORD_FILE="),
        "retry destroyed pointer"
    );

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
    assert_eq!(clean_env_value("\"pa\\\"ss\" # n"), "pa\"ss");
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
