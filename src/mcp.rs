use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::broker::Broker;
use crate::convictions;
use crate::history;
use crate::opportunities;
use crate::prices;
use crate::securities;
use crate::sync;
use crate::timings;

pub const SERVER_NAME: &str = "fire";
const SERVER_VERSION: &str = "0.1.0";

const CLIENT_ID: i32 = 120;

fn tools() -> Value {
    json!([
        {
            "name": "get_fire_securities",
            "description": "fire's universe: every security fire knows (holdings plus watchlist) with identity fields and the stored price and its timestamp, if any.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "put_price",
            "description": "Store the current market price of a security fire knows. The price must be in the security's listing currency — do not convert. Refused (with a reason) for unknown conids, wrong currency, or non-positive prices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "price": { "type": "number", "description": "the current market price, in the listing currency" },
                    "currency": { "type": "string", "description": "the listing currency, e.g. EUR" }
                },
                "required": ["conid", "price", "currency"]
            }
        },
        {
            "name": "set_security_switches",
            "description": "Set the per-security trade switches for a security fire knows: allow_buy false forbids buying it, allow_sell false forbids selling it (lifecycle exits and funding sales included). Refused for unknown conids.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "allow_buy": { "type": "boolean", "description": "allow buy orders for this security" },
                    "allow_sell": { "type": "boolean", "description": "allow sell orders for this security" }
                },
                "required": ["conid"]
            }
        },
        {
            "name": "set_security_venue",
            "description": "Route a security to a different listing venue of the same ISIN, e.g. when the primary venue has no market-data subscription (conid 29816875 to GETTEX). Pass exchange null to return to the primary venue. Refused for unknown conids.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "exchange": { "type": ["string", "null"], "description": "venue code, e.g. GETTEX / TGATE / VSE / AQEUDE; null clears the override" }
                },
                "required": ["conid", "exchange"]
            }
        },
        {
            "name": "call_pipeline",
            "description": "Run a fire pipeline on demand, without waiting for it: returns immediately with the path of its log. The run continues in the background.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pipeline_id": { "type": "string", "description": "the pipeline to run, e.g. price" },
                    "args": { "type": "object", "description": "optional arguments handed to the pipeline (e.g. {\"conids\": [123]})" }
                },
                "required": ["pipeline_id"]
            }
        },
        {
            "name": "save_opportunity_score",
            "description": "Store the opportunity judgment for a security fire knows: is NOW a good time to buy, or is it too high? The score is 0..1 (above 0.5 leans buy, 0.8+ screaming buy, below 0.3 too high), perishable — it is about this moment. Carries the full dimension breakdown and the prose reasoning. Refused (with a reason) for unknown conids, scores outside 0..=1, empty reasoning, or an incomplete dimension breakdown.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "score": { "type": "number", "description": "the overall opportunity score, 0..1" },
                    "reasoning": { "type": "string", "description": "one or two sentences of prose: why this score, now" },
                    "dimensions": {
                        "type": "object",
                        "description": "the breakdown behind the score: an object with the keys fair_value, peers, own_history, fundamental_momentum, tailwind, entry_timing, each {\"score\": 0..1, \"reasoning\": one sentence}"
                    }
                },
                "required": ["conid", "score", "reasoning", "dimensions"]
            }
        },
        {
            "name": "get_opportunities",
            "description": "Every stored opportunity judgment: conid, score, reasoning, dimensions, and the moment each was learned.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "save_conviction",
            "description": "Store the 10-year verdict for a security fire knows: is it a good 10-year investment for a retirement portfolio? The score is 0..1 (0.5 neutral; above leans own; below leans avoid), with the prose why. Current pricing and quarterly results are not its subject. Refused (with a reason) for unknown conids, scores outside 0..=1, or empty rationales.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "score": { "type": "number", "description": "the 10-year verdict, 0..1" },
                    "rationale": { "type": "string", "description": "a few sentences of prose: what earns the rating and what would move it" }
                },
                "required": ["conid", "score", "rationale"]
            }
        },
        {
            "name": "get_convictions",
            "description": "Every stored 10-year conviction: conid, score, rationale, and the moment each was learned.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "save_timing",
            "description": "Store the timing judgment for a security fire knows: is NOW a favorable moment to deploy cash into it, to hold, or to reduce? The score is 0..1 on a five-band scale — 0.00-0.19 strong sell, 0.20-0.39 sell, 0.40-0.60 hold (neutral, no edge), 0.61-0.80 buy, 0.81-1.00 strong buy. Unlike the opportunity score this is bidirectional: a low score is an active sell judgment of the moment. It is the most perishable judgment fire keeps. Refused (with a reason) for unknown conids, scores outside 0..=1, or empty reasoning.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "score": { "type": "number", "description": "the timing score, 0..1" },
                    "reasoning": { "type": "string", "description": "one or two sentences of prose: why this moment, now" }
                },
                "required": ["conid", "score", "reasoning"]
            }
        },
        {
            "name": "get_timings",
            "description": "Every stored timing judgment: conid, score, reasoning, and the moment each was learned.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "get_signals",
            "description": "Every deterministic contrarian signal: conid, score, the full metric bundle behind it (drawdown, RSI, momentum, volatility, volume surge, turn and freefall flags), and the moment it was computed. The bundle is the audit trail for the score.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "get_positions",
            "description": "Every held position as last synced from the broker: conid, quantity, average cost, market price and value in the listing currency, unrealized and realized P&L, and the sync moment. A read of the stored broker picture, not a live broker call.",
            "inputSchema": { "type": "object", "properties": {}, "required": [] }
        },
        {
            "name": "save_judgment",
            "description": "Store a judgment for a security fire knows. The kind determines which columns are written: 'conviction' (10-year quality verdict), 'opportunity' (is it cheap now), 'timing' (is now a good moment), or 'price' (current market price). Score is 0..1 for judgment kinds, or the price value for 'price'. Refused (with a reason) for unknown conids, invalid scores, or empty reasoning.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conid": { "type": "integer", "description": "fire's stable contract id for the security" },
                    "kind": { "type": "string", "enum": ["conviction", "opportunity", "timing", "price"], "description": "the kind of judgment" },
                    "score": { "type": "number", "description": "the score 0..1 (or price value for kind=price)" },
                    "reasoning": { "type": "string", "description": "prose explaining the judgment (not needed for kind=price)" },
                    "currency": { "type": "string", "description": "listing currency (required for kind=price)" },
                    "details": { "type": "object", "description": "optional JSON details (dimensions for kind=opportunity)" }
                },
                "required": ["conid", "kind", "score"]
            }
        }
    ])
}

pub fn handle(line: &str, db_path: &Path) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let req: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mcp: unreadable line skipped: {e}");
            return None;
        }
    };
    let id = req.get("id").cloned()?;
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let response = match method {
        "initialize" => json!({
            "protocolVersion": req["params"]["protocolVersion"]
                .as_str()
                .unwrap_or("2024-11-05"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
        }),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = &req["params"]["arguments"];
            let (text, is_error) = call(name, args, db_path);
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": is_error
            })
        }
        other => {
            eprintln!("mcp: unknown method {other}");
            return None;
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": response }).to_string())
}

pub fn call(name: &str, args: &Value, db_path: &Path) -> (String, bool) {
    match name {
        "get_fire_securities" => match open(db_path) {
            Ok(conn) => match prices::universe(&conn) {
                Ok(rows) => (serde_json::to_string(&rows).unwrap_or_default(), false),
                Err(e) => (format!("could not read the universe: {e}"), true),
            },
            Err(e) => (e, true),
        },
        "put_price" => put_price(args, db_path),
        "set_security_switches" => set_security_switches(args, db_path),
        "set_security_venue" => set_security_venue(args, db_path),
        "save_opportunity_score" => save_opportunity_score(args, db_path),
        "get_opportunities" => get_opportunities(db_path),
        "save_conviction" => save_conviction(args, db_path),
        "get_convictions" => get_convictions(db_path),
        "save_timing" => save_timing(args, db_path),
        "get_timings" => get_timings(db_path),
        "get_signals" => get_signals(db_path),
        "get_positions" => get_positions(db_path),
        "save_judgment" => save_judgment(args, db_path),
        "call_pipeline" => call_pipeline(args, db_path),
        other => (format!("unknown tool: {other}"), true),
    }
}

fn put_price(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("put_price needs an integer conid".into(), true),
    };
    let price = match args.get("price").and_then(Value::as_f64) {
        Some(p) => p,
        None => return ("put_price needs a numeric price".into(), true),
    };
    let currency = match args.get("currency").and_then(Value::as_str) {
        Some(c) => c,
        None => return ("put_price needs a currency string".into(), true),
    };
    let mut conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match prices::store_price(&mut conn, conid, price, currency) {
        Ok(ts) => (
            format!("stored price {price} {currency} for conid {conid} at {ts}"),
            false,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn set_security_switches(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("set_security_switches needs an integer conid".into(), true),
    };
    let allow_buy = args.get("allow_buy").and_then(Value::as_bool);
    let allow_sell = args.get("allow_sell").and_then(Value::as_bool);
    if allow_buy.is_none() && allow_sell.is_none() {
        return (
            "set_security_switches needs allow_buy and/or allow_sell".into(),
            true,
        );
    }
    for (k, v) in [("allow_buy", allow_buy), ("allow_sell", allow_sell)] {
        if args.get(k).is_some() && v.is_none() {
            return (
                format!("set_security_switches: {k} must be a boolean"),
                true,
            );
        }
    }
    let conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match securities::set_switches(&conn, conid, allow_buy, allow_sell) {
        Ok(true) => (
            format!(
                "switches for conid {conid}: allow_buy={}, allow_sell={}",
                allow_buy
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unchanged".into()),
                allow_sell
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unchanged".into())
            ),
            false,
        ),
        Ok(false) => (
            format!("unknown conid {conid}: not in the securities table"),
            true,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn set_security_venue(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("set_security_venue needs an integer conid".into(), true),
    };
    let exchange = match args.get("exchange") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_uppercase()),
        Some(_) => {
            return (
                "set_security_venue: exchange must be a venue code string or null".into(),
                true,
            )
        }
    };
    let conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match securities::set_venue_override(&conn, conid, exchange.as_deref()) {
        Ok(true) => (
            format!(
                "venue for conid {conid}: {}",
                exchange.unwrap_or_else(|| "<cleared, primary venue>".to_string())
            ),
            false,
        ),
        Ok(false) => (
            format!("unknown conid {conid}: not in the securities table"),
            true,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn get_convictions(db_path: &Path) -> (String, bool) {
    match open(db_path) {
        Ok(conn) => match convictions::load_convictions(&conn) {
            Ok(rows) => (serde_json::to_string(&rows).unwrap_or_default(), false),
            Err(e) => (format!("could not read convictions: {e}"), true),
        },
        Err(e) => (e, true),
    }
}

fn save_conviction(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("save_conviction needs an integer conid".into(), true),
    };
    let score = match args.get("score").and_then(Value::as_f64) {
        Some(s) => s,
        None => return ("save_conviction needs a numeric score".into(), true),
    };
    let rationale = match args.get("rationale").and_then(Value::as_str) {
        Some(r) => r,
        None => return ("save_conviction needs a rationale string".into(), true),
    };
    let mut conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match convictions::store_conviction(&mut conn, conid, score, rationale) {
        Ok(ts) => (
            format!("stored conviction {score} for conid {conid} at {ts}"),
            false,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn get_opportunities(db_path: &Path) -> (String, bool) {
    match open(db_path) {
        Ok(conn) => match opportunities::load_opportunities(&conn) {
            Ok(rows) => (serde_json::to_string(&rows).unwrap_or_default(), false),
            Err(e) => (format!("could not read opportunities: {e}"), true),
        },
        Err(e) => (e, true),
    }
}

fn save_opportunity_score(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("save_opportunity_score needs an integer conid".into(), true),
    };
    let score = match args.get("score").and_then(Value::as_f64) {
        Some(s) => s,
        None => return ("save_opportunity_score needs a numeric score".into(), true),
    };
    let reasoning = match args.get("reasoning").and_then(Value::as_str) {
        Some(r) => r,
        None => {
            return (
                "save_opportunity_score needs a reasoning string".into(),
                true,
            )
        }
    };
    let dimensions = match args.get("dimensions") {
        Some(d) => d.clone(),
        None => {
            return (
                "save_opportunity_score needs a dimensions object".into(),
                true,
            )
        }
    };
    let mut conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match opportunities::store_opportunity(&mut conn, conid, score, reasoning, &dimensions) {
        Ok(ts) => (
            format!("stored opportunity score {score} for conid {conid} at {ts}"),
            false,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn get_timings(db_path: &Path) -> (String, bool) {
    match open(db_path) {
        Ok(conn) => match timings::load_timings(&conn) {
            Ok(rows) => (serde_json::to_string(&rows).unwrap_or_default(), false),
            Err(e) => (format!("could not read timings: {e}"), true),
        },
        Err(e) => (e, true),
    }
}

fn save_timing(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("save_timing needs an integer conid".into(), true),
    };
    let score = match args.get("score").and_then(Value::as_f64) {
        Some(s) => s,
        None => return ("save_timing needs a numeric score".into(), true),
    };
    let reasoning = match args.get("reasoning").and_then(Value::as_str) {
        Some(r) => r,
        None => return ("save_timing needs a reasoning string".into(), true),
    };
    let mut conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    match timings::store_timing(&mut conn, conid, score, reasoning) {
        Ok(ts) => (
            format!(
                "stored timing score {score} ({}) for conid {conid} at {ts}",
                timings::band_of(score)
            ),
            false,
        ),
        Err(e) => (e.to_string(), true),
    }
}

fn get_signals(db_path: &Path) -> (String, bool) {
    match open(db_path) {
        Ok(conn) => match history::load_all_signals(&conn) {
            Ok(rows) => {
                let out: Vec<Value> = rows
                    .iter()
                    .map(|s| {
                        json!({
                            "conid": s.conid,
                            "score": s.score,
                            "bundle": s.bundle,
                            "computed_at": s.computed_at,
                        })
                    })
                    .collect();
                (serde_json::to_string(&out).unwrap_or_default(), false)
            }
            Err(e) => (format!("could not read signals: {e}"), true),
        },
        Err(e) => (e, true),
    }
}

fn get_positions(db_path: &Path) -> (String, bool) {
    match open(db_path) {
        Ok(conn) => match sync::load_positions(&conn) {
            Ok(rows) => (serde_json::to_string(&rows).unwrap_or_default(), false),
            Err(e) => (format!("could not read positions: {e}"), true),
        },
        Err(e) => (e, true),
    }
}

fn save_judgment(args: &Value, db_path: &Path) -> (String, bool) {
    let conid = match args.get("conid").and_then(Value::as_i64) {
        Some(c) => c as i32,
        None => return ("save_judgment needs an integer conid".into(), true),
    };
    let kind = match args.get("kind").and_then(Value::as_str) {
        Some(k) => k,
        None => return ("save_judgment needs a kind string".into(), true),
    };
    if !["conviction", "opportunity", "timing", "price"].contains(&kind) {
        return (
            format!("save_judgment: unknown kind '{kind}'; expected conviction, opportunity, timing, or price"),
            true,
        );
    }
    let score = match args.get("score").and_then(Value::as_f64) {
        Some(s) => s,
        None => return ("save_judgment needs a numeric score".into(), true),
    };

    let mut conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };

    let result = match kind {
        "conviction" => {
            let rationale = match args.get("reasoning").and_then(Value::as_str) {
                Some(r) => r,
                None => {
                    return (
                        "save_judgment: conviction needs a reasoning string".into(),
                        true,
                    )
                }
            };
            convictions::store_conviction(&mut conn, conid, score, rationale)
                .map_err(|e| e.to_string())
        }
        "opportunity" => {
            let reasoning = match args.get("reasoning").and_then(Value::as_str) {
                Some(r) => r,
                None => {
                    return (
                        "save_judgment: opportunity needs a reasoning string".into(),
                        true,
                    )
                }
            };
            let dimensions = args
                .get("details")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            opportunities::store_opportunity(&mut conn, conid, score, reasoning, &dimensions)
                .map_err(|e| e.to_string())
        }
        "timing" => {
            let reasoning = match args.get("reasoning").and_then(Value::as_str) {
                Some(r) => r,
                None => {
                    return (
                        "save_judgment: timing needs a reasoning string".into(),
                        true,
                    )
                }
            };
            timings::store_timing(&mut conn, conid, score, reasoning).map_err(|e| e.to_string())
        }
        "price" => {
            let currency = match args.get("currency").and_then(Value::as_str) {
                Some(c) => c,
                None => return ("save_judgment: price needs a currency string".into(), true),
            };
            prices::store_price(&mut conn, conid, score, currency).map_err(|e| e.to_string())
        }
        _ => unreachable!(),
    };

    match result {
        Ok(ts) => (
            format!(
                "stored {} judgment score {score} for conid {conid} at {ts}",
                kind
            ),
            false,
        ),
        Err(e) => (e, true),
    }
}

pub fn call_pipeline(args: &Value, db_path: &std::path::Path) -> (String, bool) {
    let conn = match open(db_path) {
        Ok(c) => c,
        Err(e) => return (e, true),
    };
    let id = match args.get("pipeline_id").and_then(Value::as_str) {
        Some(i) => i,
        None => return ("call_pipeline needs a pipeline_id".into(), true),
    };
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return (format!("invalid pipeline id: {id}"), true);
    }
    let dir = crate::config::pipelines_dir(&conn);
    let script = dir.join(format!("{id}.py"));
    if !script.is_file() {
        return (format!("no such pipeline: {id}"), true);
    }
    let python = crate::config::python_bin(&conn);
    let stdin_args = args.get("args").cloned().unwrap_or_else(|| json!({}));

    let work = crate::config::work_dir(&conn);
    let log_dir = PathBuf::from(&work).join("pipeline-runs");
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        return (format!("could not create {log_dir:?}: {e}"), true);
    }
    let log_path = log_dir.join(format!(
        "{id}-{}.log",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ));
    let log_file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(e) => return (format!("could not open {log_path:?}: {e}"), true),
    };
    let stdout = match log_file.try_clone() {
        Ok(f) => f,
        Err(e) => return (format!("could not prepare log {log_path:?}: {e}"), true),
    };
    let fire_mcp = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("fire-mcp"));
    let mut child = match Command::new(&python)
        .arg(&script)
        .env("FIRE_WORK", &work)
        .env("FIRE_MCP", fire_mcp.to_string_lossy().as_ref())
        .env("FIRE_AGENT", crate::config::agent_bin(&conn))
        .stdin(std::process::Stdio::piped())
        .stdout(stdout)
        .stderr(log_file)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (format!("could not spawn {python}: {e}"), true),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(
            serde_json::to_string(&stdin_args)
                .unwrap_or_default()
                .as_bytes(),
        );
    }
    std::mem::forget(child);
    (format!("started pipeline {id}; log at {log_path:?}"), false)
}

fn open(db_path: &Path) -> Result<Connection, String> {
    if !db_path.exists() {
        return Err(format!(
            "the database {} does not exist yet — start fire once first",
            db_path.display()
        ));
    }
    let conn = Connection::open(db_path).map_err(|e| format!("could not open database: {e}"))?;
    securities::ensure(&conn).map_err(|e| format!("could not prepare securities table: {e}"))?;
    Ok(conn)
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LivePrice {
    pub conid: i32,
    pub price: f64,
    pub currency: String,
    pub source: &'static str,
}

fn position_for(
    positions: &[crate::broker::Position],
    conid: i32,
) -> Option<&crate::broker::Position> {
    positions.iter().find(|p| p.security.conid == Some(conid))
}

pub async fn live_prices_async(db_path: &Path) -> Result<Vec<LivePrice>, String> {
    let conn = open(db_path)?;
    let rows = prices::universe(&conn).map_err(|e| format!("could not read the universe: {e}"))?;
    let addr = crate::config::gateway_addr(&conn);
    let mode = crate::settings::get_trading_mode(&conn);
    let broker = crate::broker::IbkrBroker::connect_with_mode(&addr, CLIENT_ID, mode)
        .await
        .map_err(|e| e.to_string())?;
    let positions = broker.holdings().await.map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for row in &rows {
        if let Some(pos) = position_for(&positions, row.conid) {
            out.push(LivePrice {
                conid: row.conid,
                price: pos.market_price,
                currency: row.currency.clone(),
                source: "position",
            });
            continue;
        }
        let security = crate::broker::Security {
            symbol: row.symbol.clone(),
            exchange: row.exchange.clone(),
            conid: Some(row.conid),
        };
        if let Ok(quote) = broker.delayed_price(&security).await {
            out.push(LivePrice {
                conid: row.conid,
                price: quote.price,
                currency: row.currency.clone(),
                source: "delayed",
            });
        }
    }
    Ok(out)
}

pub fn live_prices(db_path: &Path) -> Result<Vec<LivePrice>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(live_prices_async(db_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(conid: Option<i32>, symbol: &str, exchange: &str) -> crate::broker::Position {
        crate::broker::Position {
            security: crate::broker::Security {
                symbol: symbol.to_string(),
                exchange: exchange.to_string(),
                conid,
            },
            quantity: 3.0,
            average_cost: 50.0,
            market_price: 52.0,
            market_value: 156.0,
            unrealized_pnl: 6.0,
            realized_pnl: 0.0,
        }
    }

    #[test]
    fn live_prices_match_positions_by_conid() {
        let positions = vec![
            held(Some(36771903), "MOH", "ATH"),
            held(Some(29816875), "NOKIA", "HEX"),
        ];
        assert_eq!(
            position_for(&positions, 36771903).map(|p| p.security.symbol.as_str()),
            Some("MOH"),
            "conid matches even when the venue differs from the universe row"
        );
        assert_eq!(
            position_for(&positions, 29816875).map(|p| p.market_price),
            Some(52.0)
        );
        assert!(
            position_for(&positions, 999999).is_none(),
            "unknown conids fall through to the quote path"
        );
        let no_conid = vec![held(None, "MOH", "ATH")];
        assert!(
            position_for(&no_conid, 36771903).is_none(),
            "positions without a conid never match"
        );
    }

    fn fictional_db(name: &str) -> (Db, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("fire-mcp-test-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        (Db(db.clone()), db)
    }

    struct Db(PathBuf);
    impl Drop for Db {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn initialize_then_list_tools() {
        let (_db, path) = fictional_db("initialize");
        let init = handle(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            &path,
        )
        .expect("initialize replies");
        let v: Value = serde_json::from_str(&init).unwrap();
        assert_eq!(v["result"]["serverInfo"]["name"], "fire");

        let list = handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &path).unwrap();
        let v: Value = serde_json::from_str(&list).unwrap();
        let names: Vec<&str> = v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "get_fire_securities",
                "put_price",
                "set_security_switches",
                "set_security_venue",
                "call_pipeline",
                "save_opportunity_score",
                "get_opportunities",
                "save_conviction",
                "get_convictions",
                "save_timing",
                "get_timings",
                "get_signals",
                "get_positions",
                "save_judgment"
            ]
        );
    }

    #[test]
    fn put_price_tool_round_trips_and_refuses() {
        let (_db, path) = fictional_db("put_price");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(
            &mut conn,
            &[crate::broker::SecurityDetails {
                conid: 424242,
                symbol: "FAKE".into(),
                isin: "TESTNOTREAL".into(),
                cusip: None,
                long_name: "Fictional Holdings".into(),
                security_type: "STK".into(),
                industry: "Test".into(),
                category: "Test".into(),
                subcategory: "Test".into(),
                stock_type: "Common".into(),
                exchange: "TEST".into(),
                currency: "EUR".into(),
                time_zone_id: "Europe/Test".into(),
                size_increment: None,
                suggested_size_increment: None,
            }],
        )
        .unwrap();

        let ok = call(
            "put_price",
            &json!({"conid": 424242, "price": 12.5, "currency": "EUR"}),
            &path,
        );
        assert!(!ok.1, "{}", ok.0);

        let bad = call(
            "put_price",
            &json!({"conid": 424242, "price": 12.5, "currency": "USD"}),
            &path,
        );
        assert!(bad.1);
        assert!(bad.0.contains("currency mismatch"), "{}", bad.0);

        let rows = prices::universe(&Connection::open(&path).unwrap()).unwrap();
        assert_eq!(rows[0].price, Some(12.5));
    }

    #[test]
    fn save_opportunity_tool_round_trips_and_refuses() {
        let (_db, path) = fictional_db("save_opportunity");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(
            &mut conn,
            &[crate::broker::SecurityDetails {
                conid: 424242,
                symbol: "FAKE".into(),
                isin: "TESTNOTREAL".into(),
                cusip: None,
                long_name: "Fictional Holdings".into(),
                security_type: "STK".into(),
                industry: "Test".into(),
                category: "Test".into(),
                subcategory: "Test".into(),
                stock_type: "Common".into(),
                exchange: "TEST".into(),
                currency: "EUR".into(),
                time_zone_id: "Europe/Test".into(),
                size_increment: None,
                suggested_size_increment: None,
            }],
        )
        .unwrap();

        let dimensions = json!({
            "fair_value": {"score": 0.65, "reasoning": "below DCF and consensus"},
            "peers": {"score": 0.7, "reasoning": "discount to peers"},
            "own_history": {"score": 0.35, "reasoning": "re-rated vs its own past"},
            "fundamental_momentum": {"score": 0.8, "reasoning": "growth accelerating"},
            "tailwind": {"score": 0.7, "reasoning": "sector driver intact"},
            "entry_timing": {"score": 0.5, "reasoning": "no fresh dip"}
        });

        let ok = call(
            "save_opportunity_score",
            &json!({"conid": 424242, "score": 0.65, "reasoning": "modestly undervalued", "dimensions": dimensions}),
            &path,
        );
        assert!(!ok.1, "{}", ok.0);

        let hot = call(
            "save_opportunity_score",
            &json!({"conid": 424242, "score": 1.4, "reasoning": "why", "dimensions": dimensions}),
            &path,
        );
        assert!(hot.1);
        assert!(hot.0.contains("not a score"), "{}", hot.0);

        let thin = call(
            "save_opportunity_score",
            &json!({"conid": 424242, "score": 0.5, "reasoning": "why",
                    "dimensions": {"fair_value": {"score": 0.5, "reasoning": "x"}}}),
            &path,
        );
        assert!(thin.1);
        assert!(thin.0.contains("missing"), "{}", thin.0);

        let rows: Value =
            serde_json::from_str(&call("get_opportunities", &json!({}), &path).0).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["score"], json!(0.65));
    }

    #[test]
    fn save_conviction_tool_round_trips_and_refuses() {
        let (_db, path) = fictional_db("save_conviction");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(
            &mut conn,
            &[crate::broker::SecurityDetails {
                conid: 424242,
                symbol: "FAKE".into(),
                isin: "TESTNOTREAL".into(),
                cusip: None,
                long_name: "Fictional Holdings".into(),
                security_type: "STK".into(),
                industry: "Test".into(),
                category: "Test".into(),
                subcategory: "Test".into(),
                stock_type: "Common".into(),
                exchange: "TEST".into(),
                currency: "EUR".into(),
                time_zone_id: "Europe/Test".into(),
                size_increment: None,
                suggested_size_increment: None,
            }],
        )
        .unwrap();

        let ok = call(
            "save_conviction",
            &json!({"conid": 424242, "score": 0.75, "rationale": "structural tailwind"}),
            &path,
        );
        assert!(!ok.1, "{}", ok.0);

        let hot = call(
            "save_conviction",
            &json!({"conid": 424242, "score": 1.4, "rationale": "why"}),
            &path,
        );
        assert!(hot.1);
        assert!(hot.0.contains("not a score"), "{}", hot.0);

        let empty = call(
            "save_conviction",
            &json!({"conid": 424242, "score": 0.5, "rationale": "  "}),
            &path,
        );
        assert!(empty.1);

        let rows: Value =
            serde_json::from_str(&call("get_convictions", &json!({}), &path).0).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["score"], json!(0.75));
    }

    #[test]
    fn save_timing_tool_round_trips_and_refuses() {
        let (_db, path) = fictional_db("save_timing");
        let mut conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::securities::SCHEMA).unwrap();
        crate::securities::upsert(
            &mut conn,
            &[crate::broker::SecurityDetails {
                conid: 424242,
                symbol: "FAKE".into(),
                isin: "TESTNOTREAL".into(),
                cusip: None,
                long_name: "Fictional Holdings".into(),
                security_type: "STK".into(),
                industry: "Test".into(),
                category: "Test".into(),
                subcategory: "Test".into(),
                stock_type: "Common".into(),
                exchange: "TEST".into(),
                currency: "EUR".into(),
                time_zone_id: "Europe/Test".into(),
                size_increment: None,
                suggested_size_increment: None,
            }],
        )
        .unwrap();

        let ok = call(
            "save_timing",
            &json!({"conid": 424242, "score": 0.65, "reasoning": "the washout passed and the turn confirmed"}),
            &path,
        );
        assert!(!ok.1, "{}", ok.0);
        assert!(ok.0.contains("buy"), "the band rides along: {}", ok.0);

        let hot = call(
            "save_timing",
            &json!({"conid": 424242, "score": 1.4, "reasoning": "why"}),
            &path,
        );
        assert!(hot.1);
        assert!(hot.0.contains("not a score"), "{}", hot.0);

        let empty = call(
            "save_timing",
            &json!({"conid": 424242, "score": 0.5, "reasoning": "  "}),
            &path,
        );
        assert!(empty.1);

        let rows: Value = serde_json::from_str(&call("get_timings", &json!({}), &path).0).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["score"], json!(0.65));
        assert_eq!(
            rows[0]["reasoning"],
            json!("the washout passed and the turn confirmed")
        );
    }

    #[test]
    fn garbage_lines_are_skipped_not_fatal() {
        let (_db, path) = fictional_db("garbage");
        assert!(handle("not json at all", &path).is_none());
        assert!(handle("", &path).is_none());
        assert!(handle(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &path
        )
        .is_none());
    }
}
