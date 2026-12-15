//! `fire-mcp` — fire's tools, two doors, one implementation.
//!
//! - `fire-mcp serve`               speak MCP over stdio (pi and any MCP
//!   client spawn this and get `get_fire_securities`, `put_price`,
//!   `call_pipeline` as tools).
//! - `fire-mcp get-securities`      print the universe as JSON (scripts read
//!   it and parse it — no protocol involved).
//! - `fire-mcp put-price '<json>'`  store a price; prints the refusal reason
//!   and exits non-zero when the write did not land.
//! - `fire-mcp call-pipeline <id> [args-json]`
//!   start a pipeline run detached; prints its log.
//! - `fire-mcp live-prices`         print the securities the broker can price
//!   live right now (position feed or free delayed feed) as JSON; the ones
//!   absent are the agent pipeline's job.
//!
//! Scripts (pipelines) use the subcommands; agents use `serve`. Both call the
//! same functions in the `fire` library, so a tool and its CLI twin can never
//! disagree about what validation means.

use std::io::{BufRead, Write};

use fire::mcp;

fn db_path() -> String {
    std::env::var("FIRE_DB").unwrap_or_else(|_| "../fire.sqlite".to_string())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "serve".to_string());
    match command.as_str() {
        "serve" => serve(),
        "get-securities" => {
            let (text, is_error) = mcp::call(
                "get_fire_securities",
                &serde_json::json!({}),
                std::path::Path::new(&db_path()),
            );
            println!("{text}");
            std::process::exit(if is_error { 1 } else { 0 });
        }
        "put-price" => {
            let raw = args.next().unwrap_or_default();
            let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_else(|e| {
                eprintln!("put-price: argument is not JSON: {e}");
                serde_json::json!({})
            });
            let (text, is_error) =
                mcp::call("put_price", &parsed, std::path::Path::new(&db_path()));
            println!("{text}");
            std::process::exit(if is_error { 1 } else { 0 });
        }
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
            eprintln!("fire-mcp: unknown command {other}; expected serve | get-securities | put-price | call-pipeline | live-prices");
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
