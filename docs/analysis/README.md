# Sentinel — Functional Analysis

A descriptive analysis of what the Sentinel codebase **actually does**: what it does, how it does it, and when. Every claim is grounded in the source (file + symbol references included) so it can be verified against the code, not the docs.

This analysis is the foundation for the `fire` rewrite. It is descriptive, not prescriptive — it records what exists, leaving every "should fire keep/change/cut it" decision to the owner.

> **Scope note:** This covers the whole app as the code stands, including subsystems already slated for removal in `fire` (forecasting, LED, TUI). They are documented so the picture is complete; each is marked where relevant.

---

## 1. What Sentinel is

Sentinel is a **long-running, self-driving portfolio-management service** for a single personal account. It:

- mirrors a broker account (positions, trades, cash, dividends, prices, FX, metadata) into a local SQLite database,
- runs an **AI research pipeline** that produces a weekly, forward-looking (≈10-year) conviction rating per security,
- computes a **deterministic contrarian "opportunity" score** per security (buy-the-dip timing),
- fuses those into an **ideal portfolio projection**,
- runs a **planner** that turns the gap between ideal and current into lot-aware, fee-aware trade recommendations,
- and — only in `live` mode — **executes one recommended trade per window**, autonomously, with no human approval.

The human's only recurring input is **curating the universe** of securities. Everything else is automated.

**Owner's strategy in one line:** *buy low, sell high* — on a hand-curated universe of decade-horizon names, where the AI supplies long-term conviction (what to hold) and a deterministic signal supplies timing (when to act).

---

## 2. Architecture at a glance

A single Python/FastAPI process (`sentinel/app.py`) owns everything. There is no separate worker tier except the optional forecasting service and the task-runtime subprocesses it spawns.

```
Browser (Lit/Web Awesome SPA)  ·  Go TUI  ·  MCP clients  ·  Arduino LED
                              │
                              ▼
                    FastAPI (port 8000)
                              │
   ┌──────────────┬───────────┼───────────────┬─────────────────┐
   ▼              ▼           ▼               ▼                 ▼
 Portfolio     Planner     Strategy        AI / Tasks        Administration
 services      + rebalance  contrarian     research pipeline  settings/jobs/
 (valuation)   engine       (signals)      (folder tasks)     backup/MCP/LED
   │              │           │               │                 │
   └──────────────┴───────────┴───────┬───────┴─────────────────┘
                                      ▼
                                SQLite database
                                      │
                          ┌───────────┴───────────┐
                          ▼                       ▼
                   Broker (Tradernet/       Optional satellites
                   Freedom24)               LLM router · search ·
                                            pgvector memory ·
                                            forecasting service
```

Source-of-truth boundaries (from `AGENTS.md` + code):
- **Runtime config:** `Settings` + `DEFAULTS` in `sentinel/settings.py` and the `settings` DB table.
- **Schema:** DDL strings + migrations in `sentinel/database/`.
- **Fixed jobs:** `TASK_REGISTRY` in `sentinel/jobs/runner.py`.
- **AI task definitions:** `sentinel/task_definitions/` (bundled), overlaid into `$SENTINEL_HOME/tasks`.

### Major packages

| Path | Owns |
|---|---|
| `sentinel/app.py` | FastAPI lifespan, wiring, scheduler startup, static SPA serving, MCP mount |
| `sentinel/api/routers/` | HTTP contracts (~22 routers under `/api`) |
| `sentinel/database/` | SQLite connection, schema, migrations, all queries (`Database`) |
| `sentinel/services/` | Portfolio valuation (`PortfolioValuationService`) |
| `sentinel/planner/` | `AllocationCalculator`, `PortfolioAnalyzer`, `RebalanceEngine`, `Planner` facade |
| `sentinel/strategy/contrarian.py` | Deterministic price signals |
| `sentinel/ai/` | LLM client, tools, research memory, universe/artifact readers |
| `sentinel/tasks/` + `task_definitions/` | Editable folder-task runtime + bundled AI research tasks |
| `sentinel/jobs/` | Fixed APScheduler jobs (`runner.py`, `tasks.py`, `market.py`) |
| `sentinel/broker.py` | Single broker abstraction (`Broker`) — the Tradernet seam |
| `sentinel/backtester.py` | Historical simulation through the real planner |
| `sentinel/mcp_server.py` | MCP tool surface over the same services |
| `sentinel/forecasting/`, `led/`, `TUI/`, `arduino-app/` | Optional satellites / removed-in-fire |

---

## 3. Lifecycle — what happens when it starts

`sentinel/app.py` → `_sentinel_lifespan` (startup order):

1. **Database** connect (`Database().connect()`).
2. **Settings** init defaults (`Settings().init_defaults()`).
3. **Broker** connect (`Broker().connect()`).
4. **Exchange rates** sync (`Currency().sync_rates()`).
5. **Historical price backfill** (`_sync_missing_prices`): for every held symbol with `< 100` days of stored prices, fetch **10 years** of history in bulk and save. (Guarantees the contrarian signal has enough closes.)
6. Instantiate `Planner`, `Portfolio`, `Cache`.
7. **Seed default job schedules** (`db.seed_default_job_schedules()`).
8. **Market checker** init + refresh (`BrokerMarketChecker`).
9. **Job scheduler** start (`jobs.init(...)` → APScheduler, loads schedules from DB, adds all `TASK_REGISTRY` jobs).
10. **Task runtime** start (`ensure_default_tasks()` + `start_task_runtime(scheduler)`) — the AI research pipeline engine.
11. Wire scheduler into the jobs router.
12. **LED controller** start (no-op if disabled).
13. MCP session manager runs alongside (`lifespan` wraps `mcp.session_manager.run()`).

Shutdown reverses this: stop task runtime → stop jobs → stop LED → close DB.

The app also mounts all API routers under `/api`, mounts MCP at `/mcp`, and serves the built SPA from `web/dist/` with a client-side-routing catch-all.

---

## 4. The end-to-end cycle — how a month of autonomy actually flows

This is the story of the system doing its job. Timings are the **default schedules** (see §6); all are interval-based and runtime-editable.

```
 every 30–60 min            daily              weekly (chained)
 ───────────────            ─────              ─────────────────
 sync jobs ─────────────►  decay AI ratings    AI research pipeline
 (positions, trades,        toward 0.5          refresh universe
  cash, dividends,                              → analyze each security
  prices, quotes, FX,                           → rate each security (0–1)
  metadata) ──► SQLite                          → rate portfolio (A>B>C)
                       │                        → POST ratings into DB
                       ▼                        │
            planning:refresh (hourly) ◄─────────┘
                       │  AllocationCalculator → ideal portfolio
                       │  RebalanceEngine → recommendations
                       ▼
            trading:execute (30 min, 15 when market open)
                       │  re-plan from FRESH broker state
                       │  reconcile last submitted trade
                       │  pick next executable (sells before buys)
                       │  submit ONE order (live mode only)
                       ▼
            broker confirms → next cycle re-plans from confirmed state
```

Key properties of this loop:

- **Plans are disposable.** `trading_execute` re-syncs portfolio + trades and invalidates caches before deciding anything, then re-plans from **broker-confirmed** state. It never assumes an order filled just because it was submitted. (`jobs/tasks.py:trading_execute`)
- **One trade per window.** Execution submits at most one ranked transaction, then waits for the next cycle.
- **Sells before buys.** No buy executes while any planned sell is outstanding; planned sell proceeds fund purchases only after the sales complete.
- **Market hours gate execution, never planning.** The plan covers all markets regardless of opening hours; only open-market trades execute.
- **The AI rating is the destination; the contrarian score is the timing.** Ratings set *what* and *how much*; the opportunity score sets *when* and labels the sleeve. (See §5 and `planner/allocation.py`.)

---

## 5. The two brains

Sentinel separates long-term destination from short-term timing. This is the conceptual core.

### 5.1 Slow brain — AI research conviction (what / how much)

A weekly, self-chaining pipeline of **folder tasks** (see `ai-research-pipeline.md`) produces, per security, an `ai_research_multiplier` in **0..1**:

- `NULL` = never rated (never qualifies for a target; protected from being sold at a loss)
- `0.5` = neutral
- `> 0.5` = prefer (higher = stronger overweight)
- `< 0.5` / `0` = avoid / downgrade

The analysis behind each rating is **forward-looking and geopolitical**, not fundamental: announcements, politics, policy, supply-chain shifts, and their decade-horizon implications for a specific name (the owner's examples: ZZZ's sodium-battery breakthrough; Europe's rearmament lifting European defence names). A weekly **decay job** (`decay:ai_research_multipliers`) nudges stale ratings toward 0.5 (factor 0.90 every 7 days → graceful fade over ~52 weeks), so an untouched rating slowly stops mattering.

### 5.2 Fast brain — deterministic contrarian timing (when)

`strategy/contrarian.py:compute_contrarian_signal(closes)` needs ≥130 daily closes and returns, per security:

| Field | Meaning |
|---|---|
| `dd252` | drawdown from trailing 252-day high |
| `dd252_recent_min` | deepest rolling-252 drawdown in the last 42 days |
| `rsi14` | 14-period RSI |
| `mom20/60/120` | 20/60/120-day momentum |
| `vol20`, `vol_ratio` | recent volatility and its ratio to the 120-day window |
| `dip_score` | `clip((|dd252| − 0.12) / 0.23, 0, 1)` — depth of drawdown |
| `capitulation_score` | `clip((30 − rsi14) / 20, 0, 1)` — oversold contribution |
| `cycle_turn` | `1` if `mom20 > mom60 and mom20 > −0.02` (short momentum improving) |
| `freefall_block` | `1` if `mom20 < −0.12 and vol_ratio > 1.5` (catching a falling knife) |
| `opp_score` | `0.5·dip + 0.3·capitulation + 0.2·turn`, **zeroed during freefall** |
| `core_rank` | `mom120 − 0.5·vol20` |

`effective_opportunity_score(...)` then applies a **guarded entry-memory boost**: if a recent deep drawdown (`dd252_recent_min` deeper than `entry_t1_dd`) has since turned (`cycle_turn == 1`) and is not in freefall, a bounded boost (`memory_max_boost × (0.4 + 0.6·depth)`) is added — so a good dip is still actionable shortly after the price turns.

### 5.3 How they meet — the ideal portfolio

`planner/allocation.py:AllocationCalculator.calculate_ideal_portfolio()`:

1. Load all active securities + their stored `ai_research_multiplier`.
2. Compute the contrarian signal (300 days of closes) + effective opportunity score per security.
3. **Qualifying gate:** only securities with `ai_research_multiplier ≥ strategy_ideal_qualifying_threshold` (default **0.65**) **and** `allow_buy` participate in the ideal. Others get no target weight (but keep their signals so the planner can still plan sells/maintenance on legacy holdings).
4. **Weights:** qualifying ratings → `preference_tilt(rating, ai_research_multiplier_strength)` → normalized. *The AI rating alone sets long-term weights; price signals never alter them.*
5. **Sleeve label:** `opportunity` if `opp_score ≥ strategy_min_opp_score` (default **0.55**), else `core`. (A dynamic execution label, not a capital pool.)
6. **Caps:** hard `max_position_pct` (default **25%**) via water-fill; `target_cash_pct` (default **0** → deploy everything feasible; remainder shown as cash if the cap + universe size prevent full investment).
7. Optional bounded timing adjustments: dividend-reinvestment boost (uninvested dividends add to `opp_score`), and — when enabled — the forecast score (removed in `fire`).

Output: `symbol → target allocation (0..1)`, cached for the rebalance engine and APIs.

---

## 6. When things run — the fixed job schedule

From `database/main.py:seed_default_job_schedules()`. `interval` = closed-market minutes; `interval_open` = when a market is open; `timing`: 0=any, 2=during open, 3=all closed. All are runtime-editable via the jobs API/UI.

| Job | Interval | Open | Timing | What it does |
|---|---|---|---|---|
| `sync:portfolio` | 30m | 5m | any | positions from broker |
| `sync:prices` | 30m | 5m | any | historical prices |
| `sync:quotes` | 1440m | 1440m | any | current quotes |
| `sync:metadata` | 1440m | 1440m | any | security metadata |
| `sync:exchange_rates` | 60m | 60m | any | FX rates |
| `sync:trades` | 60m | 60m | any | trade history |
| `sync:cashflows` | 1440m | 1440m | any | deposits/withdrawals/taxes |
| `sync:dividends` | 1440m | 1440m | any | dividends |
| `sync:benchmarks` | 1440m | 1440m | any | benchmark roster + prices |
| `decay:ai_research_multipliers` | 1440m | 1440m | any | fade stale AI ratings toward 0.5 |
| `snapshot:backfill` | 1440m | 1440m | any | fill missing daily portfolio snapshots |
| `trading:check_markets` | 30m | 30m | open | log which markets/securities are open + actionable |
| `trading:execute` | 30m | 15m | open | **submit at most one trade** (live mode) |
| `trading:rebalance` | 60m | 60m | any | check drift, log recommendations (advisory) |
| `trading:balance_fix` | 15m | 15m | any | convert from positive → negative currency balances (avoid margin fees) |
| `planning:refresh` | 60m | 30m | any | refresh plan + recommendations |
| `forecast:run` | 10080m (weekly) | — | all closed | *(removed in fire)* generate forecasts |
| `forecast:evaluate` | 1440m | 1440m | any | *(removed in fire)* score matured forecasts |
| `backup:r2` | 1440m | 1440m | any | snapshot DB → Cloudflare R2 |

**Scheduler mechanics** (`jobs/runner.py`): APScheduler `AsyncIOScheduler`, in-memory store, `coalesce=True`, `max_instances=1`, 60s misfire grace, **15-minute timeout per job**. A background loop checks market status every 5 minutes and **reschedules jobs when open/closed flips** (swapping to `interval_open`). A startup catch-up runs `snapshot:backfill` 30s after boot (so a frequently-restarted service still fills missed daily snapshots). Every run is logged to `job_history` and marked completed/failed in `job_schedules`.

**Market timing** (`jobs/market.py`): `BrokerMarketChecker` caches broker market status (5-min TTL) and answers `is_any_market_open`, `is_security_market_open`, `are_all_markets_closed`.

The **AI research pipeline is not in this registry** — it runs on the separate durable folder-task runtime (§7, `ai-research-pipeline.md`), which has its own schedules (`scheduled_tasks`, `work_queue`, cron triggers).

---

## 7. Subsystem index (deep dives)

| Doc | Covers |
|---|---|
| [broker-and-data.md](broker-and-data.md) | The `Broker` seam, every sync job, the SQLite schema, valuation |
| [strategy-contrarian.md](strategy-contrarian.md) | The deterministic signal in full, lot classification, entry memory |
| [ai-research-pipeline.md](ai-research-pipeline.md) | Folder-task runtime, universe refresh, analyze/rate/rate-portfolio, artifacts, rating write-back |
| [planner.md](planner.md) | `AllocationCalculator`, `PortfolioAnalyzer`, `RebalanceEngine`, long-term plan |
| [trading-execution.md](trading-execution.md) | `trading_execute`, order submission, reconciliation, safety gates, research vs live |
| [runtime-and-peripherals.md](runtime-and-peripherals.md) | Task runtime internals, backtester, MCP/API surface, settings, forecasting/LED/TUI (removed) |

---

## 8. The safety model (what protects unattended money)

Because `fire` keeps the **no-human-in-the-loop** property, these guards are the load-bearing wall. They are documented in detail in `trading-execution.md`; summarized here:

- **`research` vs `live` mode** — `research` computes plans and logs, never submits. Only `live` places orders. (`settings.trading_mode`)
- **Hard gates** — `allow_buy` / `allow_sell` per security; `trade_blocked`; broker/market availability.
- **Re-plan from confirmed state** — execution re-syncs and discards caches first; never assumes a fill.
- **One trade per window**, sells before buys, open markets only.
- **Price-anomaly detection** can block a trade even when every strategy condition passes.
- **Lot sizing** (standard/coarse/jumbo), **cooldowns** (opportunity 7d, core 21d, same-side 15d), **min trade value**, **cash constraints**, **funding-sell caps** (≤2/cycle, ≤12% turnover).
- **Submitted-trade reconciliation** — a new trade waits until the previous one is broker-confirmed.
- **Backtester isolation** — simulation runs against an in-memory copy; the real DB is never modified.

---

## 9. What this means for `fire` (observations, not decisions)

Recorded so the analysis is actionable; every choice remains the owner's:

- The **broker seam is clean** — `Broker` is a single interface (~25 async methods); the rest of the app never touches Tradernet directly. Re-plumbing to IBKR is isolated behind it.
- The **brains are proven and separable** — contrarian signal, AI pipeline, allocation, and rebalance are distinct modules with clear inputs/outputs. They can be ported (or re-expressed in Rust) without touching the broker layer.
- **Complexity lives in the peripherals** — ~22 API routers, the folder-task runtime, the fixed-job registry, forecasting/LED/TUI satellites, and a large settings surface. This is where "over-complicated" concentrates.
- The **AI pipeline is the most intricate subsystem** — file-artifact-based, self-chaining, subprocess-executed, with a callback bridge. Its design (and whether `fire` keeps the editable-folder-task flexibility or collapses to a fixed weekly pipeline) is an open scope question.
- **Data the app accumulates is the real migration risk** — trades, cash flows, dividends, corporate actions, benchmarks, FX. Mapping exactly what IBKR exposes for each is a prerequisite to the schema design.