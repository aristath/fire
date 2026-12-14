//! fire — the runtime.
//!
//! A single long-running process. The `scheduler` heartbeat fires fire's jobs on
//! their intervals; the first job (`securities::sync_job`) keeps the `securities`
//! table current from live broker data. This level is deliberately `ibapi`-free:
//! jobs speak only to the `Broker` seam (`src/broker`) and fire's own types,
//! which is what keeps fire broker-agnostic and testable. It places no orders.
//!
//! # Authentication
//! Authentication is IB Gateway's job, not this program's. You log into
//! IB Gateway with your IBKR credentials (+ 2FA) and enable API access
//! (Configure → API → Settings: enable "Enable ActiveX and Socket Clients",
//! trust 127.0.0.1, disable "Read-Only API"). This program then connects to
//! that already-authenticated Gateway. There are no credentials or OAuth
//! flows inside the app — that is how the personal-account TWS API works.
//!
//! # Configuration (env, read from `.env`)
//! - `IB_GATEWAY_ADDR`  broker API socket host:port. Live IB Gateway is
//!   `127.0.0.1:4001` (default), paper `127.0.0.1:4002`; TWS uses `7496`/`7497`.
//! - `FIRE_DB`          SQLite path (default `../fire.sqlite`, one level above
//!   the repo so account data is never a candidate for committing)

use std::env;

use fire::scheduler::Scheduler;
use fire::securities::sync_job;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    env_logger::init();

    let addr = env::var("IB_GATEWAY_ADDR").unwrap_or_else(|_| "127.0.0.1:4001".to_string());
    let db_path = env::var("FIRE_DB").unwrap_or_else(|_| "../fire.sqlite".to_string());

    let mut sched = Scheduler::new();
    sched.register(sync_job(addr, db_path))?;

    println!("fire · heartbeat running — first job: securities_sync (every 30m). Ctrl-C to stop.");
    sched.run().await?;
    Ok(())
}
