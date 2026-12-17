//! `fire-mcp` — fire's tools, two doors, one implementation.
//!
//! - `fire-mcp serve`               speak MCP over stdio (pi and any MCP
//!   client spawn this and get `get_fire_securities`, `put_price`,
//!   `call_pipeline`, `save_opportunity_score` as tools).
//! - `fire-mcp get-securities`      print the universe as JSON (scripts read
//!   it and parse it — no protocol involved).
//! - `fire-mcp put-price '<json>'`  store a price; prints the refusal reason
//!   and exits non-zero when the write did not land.
//! - `fire-mcp save-opportunity '<json>'`
//!   store an opportunity judgment; prints the refusal reason and exits
//!   non-zero when the write did not land.
//! - `fire-mcp get-opportunities`   print the stored judgments as JSON.
//! - `fire-mcp save-conviction '<json>'`
//!   store a 10-year conviction; prints the refusal reason and exits
//!   non-zero when the write did not land.
//! - `fire-mcp get-convictions`     print the stored convictions as JSON.
//! - `fire-mcp save-timing '<json>'`
//!   store a timing judgment; prints the refusal reason and exits non-zero
//!   when the write did not land.
//! - `fire-mcp get-timings`         print the stored timing judgments as JSON.
//! - `fire-mcp get-signals`         print the deterministic contrarian signals
//!   with their full bundles as JSON.
//! - `fire-mcp get-positions`       print the stored broker picture of the
//!   holdings as JSON.
//! - `fire-mcp call-pipeline <id> [args-json]`
//!   start a pipeline run detached; prints its log.
//! - `fire-mcp live-prices`         print the securities the broker can price
//!   live right now (position feed or free delayed feed) as JSON; the ones
//!   absent are the agent pipeline's job.
//!
//! Scripts (pipelines) use the subcommands; agents use `serve`. Both call the
//! same functions in the `fire` library, so a tool and its CLI twin can never
//! disagree about what validation means.

use std::io::{BufRead, Read, Write};

use fire::mcp;

fn db_path() -> String {
    // No home creation and no file creation here: both would defeat the
    // startup guard that refuses an empty world. A missing database is a
    // stop, on every door.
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

/// One CLI door for the read tools: call, print, exit by error-ness.
fn read_arm(tool: &str) -> ! {
    let (text, is_error) = mcp::call(
        tool,
        &serde_json::json!({}),
        std::path::Path::new(&db_path()),
    );
    println!("{text}");
    std::process::exit(if is_error { 1 } else { 0 });
}

/// One CLI door for the write tools: parse the JSON argument, call, print,
/// exit by error-ness — a refusal lands as a non-zero exit the script can act
/// on. With no argument (or `-`), the JSON is read from stdin: a pipeline
/// session writes its judgment to a file and redirects it in, which keeps
/// quotes and newlines out of the shell's way.
fn write_arm(raw: Option<String>, tool: &str, label: &str) -> ! {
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
    let (text, is_error) = mcp::call(tool, &parsed, std::path::Path::new(&db_path()));
    println!("{text}");
    std::process::exit(if is_error { 1 } else { 0 });
}

fn main() {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "serve".to_string());
    match command.as_str() {
        "serve" => serve(),
        "get-securities" => read_arm("get_fire_securities"),
        "put-price" => write_arm(args.next(), "put_price", "put-price"),
        "set-switches" => write_arm(args.next(), "set_security_switches", "set-switches"),
        "set-venue" => write_arm(args.next(), "set_security_venue", "set-venue"),
        "save-opportunity" => write_arm(args.next(), "save_opportunity_score", "save-opportunity"),
        "get-opportunities" => read_arm("get_opportunities"),
        "save-conviction" => write_arm(args.next(), "save_conviction", "save-conviction"),
        "get-convictions" => read_arm("get_convictions"),
        "save-timing" => write_arm(args.next(), "save_timing", "save-timing"),
        "get-timings" => read_arm("get_timings"),
        "get-signals" => read_arm("get_signals"),
        "get-positions" => read_arm("get_positions"),
        "live-prices" => match fire::mcp::live_prices(std::path::Path::new(&db_path())) {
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
                std::path::Path::new(&db_path()),
            );
            println!("{text}");
            std::process::exit(if is_error { 1 } else { 0 });
        }
        other => {
            eprintln!("fire-mcp: unknown command {other}; expected serve | get-securities | put-price | set-switches | set-venue | save-opportunity | get-opportunities | save-conviction | get-convictions | save-timing | get-timings | get-signals | get-positions | call-pipeline | live-prices");
            std::process::exit(2);
        }
    }
}

/// The MCP door: read JSON-RPC lines from stdin, write replies to stdout.
fn serve() {
    let db = db_path();
    let db_path = std::path::Path::new(&db);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { continue };
        if let Some(response) = mcp::handle(&line, db_path) {
            let mut out = stdout.lock();
            if out.write_all(response.as_bytes()).is_err() || out.write_all(b"\n").is_err() {
                break; // client went away
            }
            if out.flush().is_err() {
                break;
            }
        }
    }
}
