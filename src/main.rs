//! fire — core: the IBKR connection.
//!
//! The foundation everything else builds on: attach to a running IB Gateway,
//! prove the API works, and report what is already on the account — the money
//! summary and the positions. Read-only; it places no orders.
//!
//! # Authentication
//! Authentication is IB Gateway's job, not this program's. You log into
//! IB Gateway with your IBKR credentials (+ 2FA) and enable API access
//! (Configure → API → Settings: enable "Enable ActiveX and Socket Clients",
//! trust 127.0.0.1, disable "Read-Only API"). This program then connects to
//! that already-authenticated Gateway. There are no credentials or OAuth
//! flows inside the app — that is how the personal-account TWS API works.
//!
//! # Configuration (env)
//! - `IB_GATEWAY_ADDR`  API socket host:port
//!     - `127.0.0.1:4001`  IB Gateway, **live**  (default)
//!     - `127.0.0.1:4002`  IB Gateway, **paper**
//!     - `127.0.0.1:7496` / `7497`  TWS, live / paper
//! - `IB_CLIENT_ID`     TWS API client id (default 100)

use std::env;

use ibapi::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();

    let addr = env::var("IB_GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:4001".to_string());
    let client_id: i32 = env::var("IB_CLIENT_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);

    println!("fire · core");
    println!("connecting to IB Gateway at {addr} (client_id {client_id}) ...");

    // 1) Connect. Authentication lives in IB Gateway; we attach to the
    //    already-logged-in session.
    let client = match Client::connect(&addr, client_id).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("\ncould not connect to IB Gateway at {addr}: {e:?}");
            eprintln!("is IB Gateway running and logged in, with API access enabled?");
            eprintln!("(Gateway live = 127.0.0.1:4001 · paper = 127.0.0.1:4002)");
            return Err(e.into());
        }
    };
    println!("connected.\n");

    // 2) Health check — prove the API round-trips ("can it work").
    let server_time = client.server_time().await?;
    println!("IB server time: {server_time}");
    println!("=> connection verified; the API is live.\n");

    // 3) Account summary — the money picture (net liquidation, cash, buying
    //    power, ...). "All" covers every linked account.
    println!("=== account summary ===");
    let mut summary = client
        .account_summary("All", AccountSummaryTags::ALL)
        .await?
        .filter_data();
    while let Some(row) = summary.next().await {
        match row? {
            AccountSummaryResult::Summary(s) => {
                if s.currency.is_empty() {
                    println!("  {:<10} {:<26} {}", s.account, s.tag, s.value);
                } else {
                    println!("  {:<10} {:<26} {} {}", s.account, s.tag, s.value, s.currency);
                }
            }
            AccountSummaryResult::End => break,
        }
    }

    // 4) Positions — what is actually held.
    println!("\n=== positions ===");
    let mut positions = client.positions().await?.filter_data();
    let mut n = 0;
    while let Some(item) = positions.next().await {
        match item? {
            PositionUpdate::Position(p) => {
                println!(
                    "  {:<8} {:<6} qty {:>10}  avg cost {:>12}  [acct {}]",
                    p.contract.symbol, p.contract.exchange, p.position, p.average_cost, p.account
                );
                n += 1;
            }
            PositionUpdate::End => break,
        }
    }
    if n == 0 {
        println!("  (no positions)");
    }

    println!("\ndone — {n} position(s); account summary above.");
    Ok(())
}