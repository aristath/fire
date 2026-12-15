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
//! - [`fx`] — the `fx_rates` table and the hourly job that keeps the
//!   conversion rates current, so fire can display one currency everywhere.
//! - [`agent`] — the agent backend seam: one session, one prompt, one working
//!   directory; the artifacts on disk are the contract. Today's backend is
//!   the `pi` CLI.
//! - [`pipeline`] — the AI pipeline mechanism: chains of agent sessions linked
//!   by files, defined as JSON data, driven by the scheduler.
//! - [`prices`] — the `prices` table: each security's current price and the
//!   moment fire learned it.
//! - [`watchlist`] — the `watchlist` table: the curated half of fire's
//!   universe, added through the web UI.
//! - [`web`] — the web UI: a tiny Axum server exposing the securities table
//!   (reference data from SQLite, positions and P&L live from the broker) to an
//!   Alpine.js front end styled with Catppuccin.

pub mod agent;
pub mod broker;
pub mod fx;
pub mod pipeline;
pub mod prices;
pub mod scheduler;
pub mod securities;
pub mod watchlist;
pub mod web;
