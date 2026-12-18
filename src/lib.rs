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
//! - [`pipelines`] — the scheduler trigger for pipeline scripts: pipelines
//!   are code, and this is the interval-side door that spawns them.
//! - [`prices`] — the `prices` table: each security's current price and the
//!   moment fire learned it.
//! - [`history`] — the `price_history` table (daily bars from the broker's
//!   historical API) and the `contrarian_signals` table computed from it,
//!   plus the job that keeps both current.
//! - [`contrarian`] — the deterministic contrarian signal: pure math over a
//!   close series, ported from Sentinel, no I/O.
//! - [`mcp`] — fire's MCP server: the tools agents get, spoken as JSON-RPC
//!   over stdio, with the same validation the CLI twins enforce.
//! - [`watchlist`] — the `watchlist` table: the curated half of fire's
//!   universe, added through the web UI.
//! - [`opportunities`] — the `opportunities` table: each security's current
//!   buy-now-or-too-high judgment, with the dimensions behind it.
//! - [`convictions`] — the `convictions` table: each security's current
//!   10-year verdict for a retirement portfolio, with its prose rationale.
//! - [`fire`] — the FIRE feasibility computation: pure math over stated
//!   assumptions (deposit, expenses, inflation, return) and today's value.
//! - [`settings`] — the `settings` table: fire's editable assumptions.
//! - [`nav`] — the `nav_history` table: one row per day of net liquidation,
//!   fire's own return series, and the money-weighted return solved from it.
//! - [`ideal`] — the ideal portfolio: conviction scores in, goal weights out,
//!   through a mapping whose every knob is an editable setting.
//! - [`sync`] — the broker picture copied into the database on a heartbeat:
//!   positions and account totals, so the app never calls the broker to draw.
//! - [`planner`] — how incoming money approaches the ideal portfolio: gaps,
//!   the timing score, the patience fallback, and the exit lifecycle's sells.
//! - [`executor`] — the only place a plan becomes an order: one trade per
//!   window, sells before buys, fills confirmed from broker executions, and
//!   the research/live switch gating the broker seam.
//! - [`web`] — the web UI: a tiny Axum server exposing the securities table
//!   (reference data from SQLite, positions and P&L live from the broker) to an
//!   Alpine.js front end styled with Catppuccin.

pub mod agent;
pub mod broker;
pub mod config;
pub mod contrarian;
pub mod convictions;
pub mod executor;
pub mod fire;
pub mod fx;
pub mod history;
pub mod ideal;
pub mod mcp;
pub mod nav;
pub mod opportunities;
pub mod pipelines;
pub mod planner;
pub mod prices;
pub mod scheduler;
pub mod securities;
pub mod settings;
pub mod sync;
pub mod timings;
pub mod watchlist;
pub mod web;
