# Broker, sync, and the data model

How Sentinel gets truth from the broker into SQLite, and what it stores. This is the **data layer**: the broker seam (the part `fire` re-plumbs to IBKR), the sync jobs that populate the database, the schema itself, and the valuation service that reads it back.

Sources: `sentinel/broker.py`, `sentinel/jobs/tasks.py` (sync jobs), `sentinel/database/base.py` (DDL), `sentinel/database/main.py`, `sentinel/services/valuation.py`.

---

## 1. The broker seam

`sentinel/broker.py` defines a single `Broker` class — the **only** place the app talks to the outside world's brokerage. The rest of the codebase depends on this interface, never on Tradernet/Freedom24 directly. This is the cleanest boundary in the system and the natural seam for the `fire` rewrite.

Two authentication mechanisms coexist (a coupling detail worth noting):
- **Tradernet API** key/secret (`tradernet_api_key`, `tradernet_api_secret`).
- **Freedom24 web-session login** (`freedom24_login`, `freedom24_password`) — needed because some portfolio-structure data (PRAAMS) is only served on the authenticated web UI, not the public API.

### Method surface (~25 async methods), grouped

| Group | Methods |
|---|---|
| Connection | `connect`, `connected` |
| Discovery / reference | `search_securities`, `get_available_securities`, `get_security_info`, `get_security_metadata`, `get_all_indices` |
| Market data | `get_quote`, `get_quotes`, `get_historical_prices`, `get_historical_prices_bulk`, `get_market_status`, `is_market_open` |
| Portfolio | `get_portfolio` |
| Orders | `buy`, `sell`, `has_pending_orders` |
| Watchlists / universe | `get_user_stock_lists`, `get_default_stock_list`, `add_stock_list_ticker`, `delete_stock_list_ticker` |
| Account history | `get_trades_history`, `get_cash_flows`, `get_corporate_actions` |

Notes:
- `get_portfolio` is the workhorse: positions **and** cash balances in one call.
- `buy`/`sell` return a broker **order id** (used for reconciliation — see [trading-execution.md](trading-execution.md)).
- The universe is mirrored to the broker's **Favorites** (`add/delete_stock_list_ticker`), so curating the universe in Sentinel also updates the broker-side list.
- `get_corporate_actions` exists on the interface; corporate-action handling is light in the current app.

---

## 2. Sync jobs — pulling truth inward

Fixed APScheduler jobs (registry in `jobs/runner.py`, bodies in `jobs/tasks.py`). Each maps a broker method to a database table. Schedules in the [README §6](README.md#6-when-things-run--the-fixed-job-schedule).

| Job | Broker call | Writes | Notes |
|---|---|---|---|
| `sync_portfolio` | `get_portfolio` | `positions`, `cash_balances` | Runs most often (30m closed / 5m open) |
| `sync_prices` | `get_historical_prices_bulk` | `prices` | Backfills history; chunked for large universes |
| `sync_quotes` | `get_quotes` | `cache` (quote rows) | Daily; quotes are ephemeral, cached with TTL |
| `sync_metadata` | `get_security_metadata` | `securities` (metadata + `data` JSON) | Daily |
| `sync_exchange_rates` | `Currency().sync_rates()` | `fx_rates_history` | Hourly; drives all EUR conversion |
| `sync_trades` | `get_trades_history` | `trades` | Dedup via UNIQUE `broker_trade_id`; raw broker JSON kept in `trades.raw_data` |
| `sync_cashflows` | `get_cash_flows` | `cash_flows` | Deposits/withdrawals/taxes; dedup via `content_hash` |
| `sync_dividends` | (dividend history) | `dividends` | Feeds the dividend-reinvestment boost |
| `sync_benchmarks` | `get_all_indices` | `benchmarks`, `benchmark_prices` | Daily |

**Write discipline** (from `database/` + `AGENTS.md`): money-adjacent writes run inside `BEGIN IMMEDIATE` transactions; history is deduplicated on natural keys (`broker_trade_id`, `content_hash`) so re-syncing is idempotent. Raw provider payloads are preserved in JSON columns (`securities.data`, `trades.raw_data`) rather than being discarded after parsing.

**Startup backfill** (`app.py:_sync_missing_prices`): on boot, any held symbol with `< 100` stored price days gets **10 years** of history fetched in bulk, so the contrarian signal (needs ≥130 closes) always has enough data.

---

## 3. The data model — SQLite, 27 tables

Single embedded SQLite file (`sentinel/database/base.py` DDL + migrations). No daemon, no server. Tables group by function:

### Money & portfolio (the ledger)
- **`positions`** — current holdings (symbol, quantity, avg cost, currency).
- **`trades`** — executed transactions; UNIQUE `broker_trade_id`; `raw_data` JSON.
- **`cash_balances`** — per-currency cash.
- **`cash_flows`** — deposits/withdrawals/taxes; `content_hash` dedup. (Drives `avg_monthly_net_deposit`.)
- **`dividends`** — dividend events.
- **`portfolio_snapshots`** — daily composition/value snapshots (for performance charts; backfilled by `snapshot:backfill`).

### Market data (time series)
- **`prices`** — daily closes per symbol (the signal's input).
- **`benchmarks`**, **`benchmark_prices`** — benchmark roster + history (e.g. `VWCE.EU`).
- **`fx_rates_history`** — FX rates for EUR conversion.

### Reference & universe
- **`securities`** — the curated universe: symbol, `allow_buy`, `allow_sell`, `ai_research_multiplier`, `ai_research_multiplier_analysis`, aliases, `data` JSON. The AI pipeline writes ratings here.
- **`settings`** — runtime config key/value (seeded from `DEFAULTS`).
- **`cache`** — generic cached rows (quotes, computed bundles) with TTL.

### Orchestration — fixed jobs
- **`job_schedules`** — one row per fixed job (interval, interval_open, timing, enabled). Runtime-editable.
- **`job_history`** — run log (start/end, status, error).

### Orchestration — folder-task runtime
- **`scheduled_tasks`**, **`scheduled_task_state`** — task definitions + their cron/schedule state.
- **`work_queue`** — durable queue of task runs.
- **`task_runs`**, **`task_run_events`**, **`task_run_checkpoints`** — run records, event stream, checkpoints (durable, resumable execution). See [runtime-and-peripherals.md](runtime-and-peripherals.md).

### Planner & strategy state
- **`planner_state`** — arbitrary key/value the planner persists (e.g. the submitted-trade record, `fallback_wait_started_at`).
- **`strategy_state`** — per-symbol lifecycle state: `tranche_stage`, `scaleout_stage`, `last_entry_price/ts`, `last_rotation_ts`, `sleeve`. Updated after each confirmed fill.

### Forecasting *(removed in `fire`)*
- **`forecast_runs`**, **`forecast_points`**, **`forecast_scores`**, **`forecast_evaluations`** — the ML timing satellite's tables. Documented for completeness; dropped in `fire`.

### Design characteristics
- **One store, two workloads:** the same SQLite file holds the ACID money ledger *and* the price time series. This is why SQLite was chosen over an all-files approach — the ledger needs transactions, dedup, and indexes that files would force you to hand-roll.
- **Hybrid storage:** structured facts in columns; raw provider payloads and AI analysis preserved as JSON/markdown-ish text (`securities.data`, `trades.raw_data`, `ai_research_multiplier_analysis`).
- **Idempotent re-sync:** natural-key uniqueness makes every sync job safe to re-run.

---

## 4. Valuation — reading the data back

`sentinel/services/valuation.py:PortfolioValuationService.current()` builds the one live valuation used by the portfolio APIs, MCP, and the planner.

Flow:
1. `_account_state()` → positions + cash from the broker (`get_portfolio`); falls back to the DB if the broker is unreachable.
2. If `simulated_cash_eur` is set (research/backtest), cash is **overridden** with that value.
3. Fetch current quotes (`get_quotes`); fall back to cached quotes up to `QUOTE_FALLBACK_TTL_SECONDS = 3600`.
4. Load all securities (`active_only=False`).
5. `PositionCalculator(currency_converter=Currency)` computes per-position `value_local`, `value_eur`, `invested_eur`, `profit_pct`, intraday P&L.
6. Totals: `positions_total_eur`, `total_cash_eur`, `total_value_eur`, `portfolio_return_pct`, `intraday_pnl_eur`, `intraday_count`.

This service is the **single source of live valuation** — the planner, APIs, and MCP all consume it rather than recomputing.

---

## 5. What this means for `fire`

- **The broker seam is the re-plumbing point.** `fire` implements the same interface (or a Rust trait) against IBKR; nothing above it changes. The two-auth mechanism (API key + web session) is a Tradernet/Freedom24 artifact that IBKR does not share — IBKR uses the TWS API via IB Gateway.
- **The data model is mostly portable, but history re-sourcing is the real migration risk.** `trades`, `cash_flows`, `dividends`, `corporate_actions`, `benchmarks`, and `fx_rates_history` all came from Tradernet/Freedom24. IBKR exposes different endpoints and shapes for each (flex web service for statements, TWS API for historical data). Mapping **exactly** what IBKR provides for each table is a prerequisite to finalizing the schema.
- **Order placement is the easy part;** the hard part is reconciling account history from a different provider and backfilling enough price/dividend history for the signals and performance charts to work on day one.
- **The ledger's idempotent re-sync design is worth keeping** — it's what makes unattended operation safe (a re-run never double-counts a trade or cash flow).