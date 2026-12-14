//! fire — an autonomous FIRE / retirement investment app.
//!
//! This library is fire's reusable core, split from the `fire` binary so the
//! seams are public API that tests and the backtester can mock:
//!
//! - [`broker`] — the [`broker::Broker`] seam: fire's port to its broker, with
//!   [`broker::IbkrBroker`] as the one adapter that knows IBKR exists.
//! - [`scheduler`] — the heartbeat: runs [`scheduler::Job`]s on intervals,
//!   pulling in stale dependencies (with freshness windows) before each run.
//! - [`securities`] — the `securities` table and the job that keeps it current.

pub mod broker;
pub mod scheduler;
pub mod securities;
