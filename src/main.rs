//! fire — core: attach to IB Gateway and read the account through the [`Broker`] seam.
//!
//! The foundation everything else builds on. This binary is deliberately
//! `ibapi`-free: it constructs an [`IbkrBroker`], then speaks *only* to the
//! [`Broker`] trait and fire's own types. All IBKR machinery lives behind that
//! seam (see `src/broker`), which is what keeps the rest of fire broker-agnostic
//! and testable. Read-only; it places no orders.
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
//! - `IB_CLIENT_ID`     TWS API client id (default 100; use a unique id per app)

use std::env;

mod broker;

use broker::{Broker, IbkrBroker};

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

    let broker = match IbkrBroker::connect(&addr, client_id).await {
        Ok(b) => b,
        Err(e) => {
            eprintln!("\ncould not connect to IB Gateway at {addr}: {e}");
            eprintln!("is IB Gateway running and logged in, with API access enabled?");
            eprintln!("(Gateway live = 127.0.0.1:4001 · paper = 127.0.0.1:4002)");
            return Err(e.into());
        }
    };
    println!("connected.\n");

    // The account's money picture.
    println!("=== account ===");
    let account = broker.account().await?;
    println!(
        "  net liquidation {:>14.2}\n  cash              {:>14.2}\n  buying power      {:>14.2}",
        account.net_liquidation, account.cash, account.buying_power
    );

    // What is actually held.
    println!("\n=== holdings ===");
    let holdings = broker.holdings().await?;
    for h in &holdings {
        println!(
            "  {:<8} {:<6} qty {:>10}  avg cost {:>12}",
            h.security.symbol, h.security.exchange, h.quantity, h.average_cost
        );
    }
    if holdings.is_empty() {
        println!("  (no positions)");
    }

    // The current price of the first holding — proves the read path *and* the
    // market-data path through the same seam.
    if let Some(first) = holdings.first() {
        println!("\n=== current price ({})", first.security.symbol);
        match broker.current_price(&first.security).await {
            Ok(q) => println!(
                "  {} = {:.4}  (bid {:?} · ask {:?})",
                q.security.symbol, q.price, q.bid, q.ask
            ),
            Err(e) => println!("  could not get price: {e}"),
        }
    }

    println!(
        "\ndone — {} position(s); account + one price read through the Broker seam.",
        holdings.len()
    );
    Ok(())
}