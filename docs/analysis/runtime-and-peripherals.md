# Runtime & peripherals

Everything around the core brain: the durable task runtime, the backtester, the external surfaces (HTTP API + MCP), the settings surface, and the optional satellites already slated for removal in `fire` (forecasting, LED/Arduino, TUI).

Sources: `sentinel/tasks/runtime.py`, `sentinel/backtester.py`, `sentinel/api/routers/`, `sentinel/mcp_server.py`, `sentinel/settings.py`, `sentinel/forecasting/`, `sentinel/led/`, `TUI/`, `arduino-app/`.

---

## 1. The task runtime (general-purpose executor)

`tasks/runtime.py` is a **durable subprocess execution runtime** — a small job system in its own right. (Its AI-specific use is documented in [ai-research-pipeline.md](ai-research-pipeline.md); here it's described as machinery.)

- **Durable queue:** `work_queue` table; `enqueue_task`, `list_runs`, `get_run`, `stop_run`.
- **Worker loop:** `_worker_loop` / `_execute` pull queued items and run each task as a **subprocess** in its artifact working directory (`cwd = @/tasks/artifacts/{{task-id}}`), with a per-task timeout (AI tasks: 12 h).
- **Callback bridge:** `_serve_bridge` / `_handle_call` let task steps call back into Sentinel (HTTP API, LLM) without their own credentials or wiring.
- **Durable state:** `task_runs`, `task_run_events` (event stream), `task_run_checkpoints` (resumable execution).
- **Scheduling:** `sync_task_schedules` / `resync_task_schedules` register triggers with the shared APScheduler; `evaluate_stale_schedules` + `_scheduled_item_is_current` drive the **freshness** policy (`schedulePolicy.staleAfterSeconds`, `runWhen: idle`).
- **Startup readiness:** `_wait_for_api_ready` ensures the HTTP API is up before tasks that call it run.

This is genuinely flexible (editable, file-based tasks, durable and resumable) — and it is a large amount of machinery. Whether `fire` needs a *general* runtime or just a *fixed weekly AI pipeline* is the open scope question.

---

## 2. The backtester

`backtester.py:Backtester` simulates portfolio performance over historical periods.

- **Uses the real logic.** It injects the **actual** `Planner`, `Portfolio`, and trading code paths — so a backtest exercises the same decisions the live system makes, not a re-implementation.
- **Isolated.** Runs against an in-memory `SimulationDatabase`; **the real database is never modified.** Prices are scoped to the simulated `as_of_date` using trusted DB snapshots (the price validator is skipped in as-of mode).
- **Config** (`BacktestConfig`): `start_date`, `end_date`, `initial_capital`, `monthly_deposit`, `rebalance_frequency` (daily / weekly / monthly).
- **Metrics:** max drawdown, Sharpe (annualized), and the portfolio-value trajectory; streamed as an async generator of `progress` events.

For `fire`, this is the tool that validates any rewrite: replay history through the Rust planner and compare against Sentinel's recommendations and outcomes. The "real logic via DI" property is worth preserving — a backtester that re-implements the strategy proves nothing.

---

## 3. External surfaces

### HTTP API (`/api/*`)
~24 FastAPI routers (`sentinel/api/routers/`), grouped:

| Group | Routers |
|---|---|
| Portfolio & data | `portfolio`, `prices`, `cashflows`, `exchange_rates`, `markets`, `pulse`, `securities`, `meta` |
| Decisions | `planner`, `trading`, `trading_actions`, `backtest` |
| AI & tasks | `ai`, `tasks`, `memory` |
| Operations | `jobs`, `settings`, `system`, `backup`, `cache` |
| Removed in `fire` | `led`, `forecasts` |

The SPA (Lit/Web Awesome, `web/dist/`) and MCP clients both consume these. The AI pipeline writes ratings back through `securities` (`POST /api/securities/preference`).

### MCP server (`/mcp`)
`sentinel/mcp_server.py` exposes the app's capabilities as **MCP tools** over the same services (so an AI agent can drive Sentinel). Tools include: health/status (broker, mode, version), portfolio, allocations (current/ideal/post-plan + risk/return/concentration), P&L history & summary, performance (vs benchmark, alpha), multi-year **projections** (explicitly "not a forecast"), securities detail, universe list, broker symbol search, broker metadata, historical prices, price sync, add/remove universe securities, and update preferences (`allow_buy/sell`, `ai_research_multiplier`, analysis).

The MCP surface is a **must-have for `fire`** and "will evolve" — it's a transport adapter over the services, cheap to keep and easy to extend.

---

## 4. The settings surface

`settings.py:DEFAULTS` + the `settings` table hold all runtime config (editable via `settings` API/UI). Major groups:

| Group | Keys (defaults) |
|---|---|
| **Mode** | `trading_mode` (`research`) |
| **Fees** | `transaction_fee_fixed` (€2), `transaction_fee_percent` (0.2%) |
| **Position limits** | `max_position_pct` (25), `min_position_pct` (2), `min_trade_value` (€400) |
| **Cash** | `min_cash_buffer` (0.5%), `target_cash_pct` (0), `simulated_cash_eur` |
| **FIRE planning** | `fire_monthly_expenses_eur`, `fire_expected_inflation_pct` (2.11) |
| **Rebalancing** | `rebalance_threshold_pct` (5), `performance_benchmark_symbol` (`VWCE.EU`) |
| **Dividends** | `max_dividend_reinvestment_boost` (0.15) |
| **Broker creds** | `tradernet_api_key/secret`, `freedom24_login/password` *(IBKR replaces these)* |
| **Contrarian strategy** | `strategy_min_opp_score` (0.55), `strategy_ideal_qualifying_threshold` (0.65), `strategy_entry_t1/t2/t3_dd` (−0.10/−0.16/−0.22), `strategy_entry_memory_days` (45), `strategy_memory_max_boost` (0.12), lot classes (0.08/0.30), cooldowns (opp 7d / core 21d / same-side 15d), `strategy_rotation_time_stop_days` (90), `strategy_fallback_wait_days` (30), funding caps (2 sells, 12% turnover), `strategy_funding_conviction_bias` (1.0) |
| **AI research** | `ai_research_multiplier_strength` (5.0), `ai_research_multiplier_decay_factor` (0.90), `ai_research_multiplier_decay_interval_days` (7) |
| **AI runtime** | `ai_llm_base_url`, `ai_llm_api_key` |
| **Forecasting** *(removed)* | `forecasting_enabled`, `forecasting_service_url`, `forecasting_provider` (`toto2`), model, horizon, weights |
| **UI** | `ui_securities_table_columns` |

This is where "too many options" concentrates: ~60 keys, many of them strategy micro-tunables. They are **behaviour**, not noise — but `fire` can expose fewer knobs behind better defaults.

---

## 5. Optional satellites (removed / deferred in `fire`)

### Forecasting — *removed*
A model-agnostic time-series layer; first provider **Toto 2.0** (`Datadog/Toto-2.0-1B`), running as a **separate service** (own venv, port 8010). Tables `forecast_runs/points/scores/evaluations`; jobs `forecast:run` (weekly) and `forecast:evaluate` (daily); a `forecasting_score` blended into the planner's timing (`strategy_forecast_timing_weight`, default 0.15). **The strategy is fully independent of it** — removing it does not destabilize the planner (the blend is gated off).

### LED / Arduino — *out*
`sentinel/led/` + `arduino-app/`: a physical LED status indicator driven by a controller + task. Removed from `fire`.

### TUI — *deferred*
`TUI/`: a Go-based terminal UI. Deferred in `fire` (not now); the web SPA + MCP cover interaction meanwhile.

### Chat / memory / tools — *part of the AI surface*
`ai/chat_tools.py`, `ai/tools.py`, `ai/memory.py` (mem0 vector memory), `ai/llm.py` (OpenAI-compatible client). These power the AI pipeline and any chat interface; `fire` keeps the LLM client and can keep/drop mem0 depth.

---

## 6. What this means for `fire`

- **The peripherals are where "over-complicated" lives** — ~24 API routers, a general task runtime, ~60 settings, three satellites. The core brain (strategy + planner + execution) is comparatively compact and clean.
- **Keep:** the backtester (real-logic, isolated — it's the validation tool for the rewrite), the MCP surface (must-have), the settings *mechanism* (with far fewer exposed knobs), and the LLM client.
- **Reconsider:** the general task runtime (vs a fixed weekly pipeline), mem0 accumulation depth, and the macro-bucket track.
- **Drop cleanly:** forecasting, LED/Arduino, TUI (for now), and the Tradernet/Freedom24 credential settings (replaced by IBKR/Gateway config).
- **The rewrite's leverage is subtraction:** the proven decision core can be expressed in Rust with a fraction of the surrounding machinery — provided the safety model (mode gate, one-trade-per-window, reconcile-before-replan) and the strategy rules port faithfully.