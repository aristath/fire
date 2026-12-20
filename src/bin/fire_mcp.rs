use std::io::{BufRead, Read, Write};
use std::path::Path;

use fire::mcp;

fn database_path() -> String {
    let db = fire::config::db_path();
    if !db.exists() {
        if fire::config::fire_home().exists() {
            eprintln!(
                "fire-mcp: the database {} is gone — restore it from backup; \
                 fire will not start empty",
                db.display()
            );
        } else {
            eprintln!(
                "fire-mcp: the database {} does not exist yet — start fire once first",
                db.display()
            );
        }
        std::process::exit(1);
    }
    db.to_string_lossy().into_owned()
}

fn read_command(tool: &str, db_path: &Path) -> ! {
    let (text, is_error) = mcp::call(tool, &serde_json::json!({}), db_path);
    println!("{text}");
    std::process::exit(if is_error { 1 } else { 0 });
}

fn write_command(raw: Option<String>, tool: &str, label: &str, db_path: &Path) -> ! {
    let raw = match raw {
        Some(r) if r != "-" => r,
        _ => {
            let mut buf = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                eprintln!("{label}: could not read stdin: {e}");
                std::process::exit(2);
            }
            buf
        }
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
        eprintln!("{label}: argument is not JSON: {e}");
        serde_json::json!({})
    });
    let (text, is_error) = mcp::call(tool, &parsed, db_path);
    println!("{text}");
    std::process::exit(if is_error { 1 } else { 0 });
}

fn main() {
    let db_path = database_path();
    let db_path_ref = Path::new(&db_path);
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "serve".to_string());
    match command.as_str() {
        "serve" => serve(db_path_ref),
        "get-securities" => read_command("get_fire_securities", db_path_ref),
        "put-price" => write_command(args.next(), "put_price", "put-price", db_path_ref),
        "set-switches" => write_command(
            args.next(),
            "set_security_switches",
            "set-switches",
            db_path_ref,
        ),
        "set-venue" => write_command(args.next(), "set_security_venue", "set-venue", db_path_ref),
        "save-opportunity" => write_command(
            args.next(),
            "save_opportunity_score",
            "save-opportunity",
            db_path_ref,
        ),
        "get-opportunities" => read_command("get_opportunities", db_path_ref),
        "save-conviction" => write_command(
            args.next(),
            "save_conviction",
            "save-conviction",
            db_path_ref,
        ),
        "get-convictions" => read_command("get_convictions", db_path_ref),
        "save-timing" => write_command(args.next(), "save_timing", "save-timing", db_path_ref),
        "get-timings" => read_command("get_timings", db_path_ref),
        "get-signals" => read_command("get_signals", db_path_ref),
        "get-positions" => read_command("get_positions", db_path_ref),
        "save-judgment" => {
            write_command(args.next(), "save_judgment", "save-judgment", db_path_ref)
        }
        "live-prices" => match fire::mcp::live_prices(db_path_ref) {
            Ok(rows) => {
                println!("{}", serde_json::to_string(&rows).unwrap_or_default());
            }
            Err(e) => {
                eprintln!("live-prices: {e}");
                std::process::exit(1);
            }
        },
        "call-pipeline" => {
            let id = args.next().unwrap_or_default();
            let raw = args.next().unwrap_or_else(|| "{}".to_string());
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({}));
            let (text, is_error) = mcp::call(
                "call_pipeline",
                &serde_json::json!({"pipeline_id": id, "args": parsed}),
                db_path_ref,
            );
            println!("{text}");
            std::process::exit(if is_error { 1 } else { 0 });
        }
        other => {
            eprintln!("fire-mcp: unknown command {other}; expected serve | get-securities | put-price | set-switches | set-venue | save-opportunity | get-opportunities | save-conviction | get-convictions | save-timing | get-timings | get-signals | get-positions | save-judgment | call-pipeline | live-prices");
            std::process::exit(2);
        }
    }
}

fn serve(db_path: &Path) {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { continue };
        if let Some(response) = mcp::handle(&line, db_path) {
            let mut out = stdout.lock();
            if out.write_all(response.as_bytes()).is_err() || out.write_all(b"\n").is_err() {
                break;
            }
            if out.flush().is_err() {
                break;
            }
        }
    }
}
