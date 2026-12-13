# fire — 00 · Foundation: runtime shape & core loop

**Status:** agreed · **Date:** 2026-12-12
**Scope:** how `fire` runs as a system — the skeleton every other topic plugs into.
Login / authentication is a prerequisite and is **done & proven** (see
[`../design/authentication.md`](../design/authentication.md)); this doc starts
from "the gateway is up and `fire` can attach to it."

## The one-paragraph version

`fire` is a **single Rust/Tokio process** driven by a **small hand-rolled interval
scheduler**. Jobs are *data + a function*; they run on intervals that adapt to
market state, each wrapped in a timeout and structured logging. **SQLite is the
source of truth for state; schedules are frozen config.** We start with **one**
runtime — the AI research pipeline plugs in as just another job. This is
Sentinel's proven shape with the over-complication removed; everything we leave
out can be added back later **without re-architecting**.

## The shape

```text
        ┌────────────────────────── one Tokio process ──────────────────────────┐
        │                                                                        │
        │   scheduler (hand-rolled interval loops, one task per job)             │
        │     ├─ job: sync:portfolio   ─┐                                        │
        │     ├─ job: sync:prices       │                                        │
        │     ├─ job: planning:refresh  ├──► AppContext ──► Broker ──► IB Gateway │
        │     ├─ job: trading:execute   │                  └──► Store (SQLite)   │
        │     ├─ job: decay:ai_ratings  │                                        │
        │     ├─ job: ai:research       │                                        │
        │     └─ job: …                 ┘                                        │
        │                                                                        │
        │   (later topics) Axum web server + MCP — same process, same AppContext  │
        └────────────────────────────────────────────────────────────────────────┘
```

## Decisions

### 1. One process
A single binary hosts the scheduler, the broker connection (`ibapi` is
async/Tokio, so it fits natively), and — in later topics — the Axum web server
and the MCP server. No worker tiers, no microservices. This is Sentinel's shape
(one FastAPI process owned everything) and it is the correct amount of
complication for a single-account personal app.

### 2. A hand-rolled interval scheduler — not APScheduler, not cron
Each job is a spawned task running a trivial loop:

```text
startup_stagger  (one-time, so jobs don't all hit the broker at boot)
loop {
    market_open = market.is_any_market_open()      // TTL-cached, see #5
    if gate allows market_open:
        run job  with a 15-minute timeout           // timeout guards a hang
    sleep( market_open ? interval_open : interval_closed )
}
```

~80 lines, zero scheduler dependencies, fully transparent. It reproduces
Sentinel's proven scheduler semantics *for free*:

| Sentinel (APScheduler) | fire (hand-rolled) |
|---|---|
| `IntervalTrigger(minutes=N)` | `sleep(N)` |
| `max_instances=1` (no self-overlap) | inherent — one sequential loop can't overlap itself |
| `coalesce=True` (missed fires collapse) | inherent — sleep happens *after* the run |
| 15-min `JOB_TIMEOUT` | `tokio::time::timeout` |
| `misfire_grace_time=60` | moot — there is no separate fire queue to misfire |

### 3. `run-first-then-sleep` removes a Sentinel hack
Sentinel needed a special **startup catch-up** task because APScheduler's daily
(1440-min) jobs would not fire until 24h *after* boot — so a frequently-restarted
service never ran them. In our loop every job runs once shortly after startup
(after its one-time stagger), *then* sleeps. A daily job can never "never fire on
restart." We are simpler than the thing we are copying.

### 4. Jobs are data + a function
A job is a small struct in a list; its body is an async function over a shared
context. This is Sentinel's `TASK_REGISTRY` + dependency injection, in Rust:

```text
Job {
    name,
    interval_closed,     // Duration — market closed
    interval_open,       // Duration — market open
    gate,                // Any | MarketOpen
    startup_stagger,     // one-time initial offset
    run,                 // async fn(&AppContext)
}

AppContext {             // the shared singletons (Arc'd)
    db,                  // SQLite handle  (source of truth for state)
    broker,              // the IBKR seam  (#01)
    planner,             // ideal portfolio + recommendations (#04)
    market,              // TTL-cached MarketChecker (#5)
    config, settings,    // frozen config (#6) + runtime settings (#06)
    // … strategy, ai, etc. fill in as later topics land
}
```

*(Sketches, not final types — exact signatures are an implementation detail.)*
Adding behaviour later = adding an entry to the job list.

### 5. Market-awareness — but the global flip-loop disappears
Sentinel ran a background loop that checked market status every 5 minutes and,
**when open/closed flipped, rescheduled every job** — because APScheduler's
triggers were fixed once set. A self-sleeping loop doesn't need that: each job
reads `market.is_any_market_open()` right before it sleeps and picks
`interval_open` or `interval_closed`. One shared `MarketChecker` (TTL-cached,
exactly like Sentinel's `BrokerMarketChecker`) serves all jobs so they don't each
hammer the broker. Execution jobs additionally **gate** on `MarketOpen` (they wake
on schedule but skip their work while closed).

Sentinel had a four-value `market_timing` taxonomy (any / after-close / during-open
/ all-closed). We start with a two-value `Gate { Any, MarketOpen }` — that covers
every job we actually have. A weirder gate can be added if one ever needs it.

### 6. Schedules are frozen config, not DB-editable
Intervals live in a `Config` struct — sensible defaults in code, optionally
overridable from a file/env. **No `job_schedules` table, no schedule-editing UI.**
Sentinel stored schedules in the DB and rebuilt them at boot so the UI could tune
cadence live; that is real weight and we don't need it to start. (This answers the
"settings surface" scope question early, in favour of simple — revisit only if we
actually tune cadence from the UI.)

### 7. One runtime to start — the AI pipeline is just a job
Sentinel ran a **second, separate runtime** for AI research (durable folder-task
subprocesses, freshness-driven, outside `TASK_REGISTRY`). We start with **one**
runtime: the weekly AI research plugs into the same scheduler as a job
(`ai:research`). If the proven strategy later proves it needs durable,
checkpointed, resumable tasks, we revisit that at [#03](README.md) — but the
simple start is one runtime, and the skeleton doesn't change either way.

### 8. SQLite is the source of truth for *state*, not schedules
Positions, trades, prices, quotes, cash flows, dividends, FX, ratings,
recommendations, snapshots — all in the DB (schema is [#02](README.md)). The
scheduler reads **no** configuration from it. Run history starts as structured
logs (`tracing`); we add a `job_history` table only if we want durable run history.

## The initial beat (illustrative)

fire's reduced job set. Exact cadences are config ([#06](README.md)); the AI job is
a placeholder until [#03](README.md).

| Job | Closed → Open | Gate | Purpose |
|---|---|---|---|
| `sync:portfolio` | 30m → 5m | any | positions from IBKR |
| `sync:prices` | 30m → 5m | any | historical prices (feeds contrarian) |
| `sync:trades` | 60m | any | trade history |
| `sync:cashflows` | daily | any | deposits / withdrawals / taxes |
| `sync:dividends` | daily | any | dividends |
| `sync:exchange_rates` | 60m | any | FX |
| `sync:quotes` | daily | any | current quotes |
| `sync:metadata` | daily | any | security metadata |
| `decay:ai_ratings` | daily | any | fade AI conviction toward neutral |
| `snapshot:backfill` | daily | any | fill missing daily portfolio snapshots |
| `planning:refresh` | 60m → 30m | any | ideal portfolio + recommendations |
| `ai:research` | weekly | any | AI research pipeline *(placeholder → #03)* |
| `trading:execute` | 30m → 15m | **market open** | submit **at most one** trade |
| `trading:balance_fix` | 15m | any | convert away negative-currency balances |

Deferred or cut from Sentinel's 19: `forecast:run` / `forecast:evaluate` (cut),
LED (cut), `backup:r2` (deferred → [#10](README.md)), `trading:rebalance` +
`trading:check_markets` (advisory/observability — fold in or defer).

## What we deliberately dropped (and when it comes back)

| Sentinel had | fire starts with | add back when |
|---|---|---|
| DB-editable schedules + UI | frozen config | we actually tune cadence from the UI |
| Global market-flip reschedule loop | per-job self-adjusting sleep | never — already simpler |
| Separate AI folder-task runtime | AI as a scheduler job | #03, if durability is needed |
| Full `market_timing` taxonomy | one `MarketOpen` gate | a job needs a weirder gate |
| startup catch-up task | run-first-then-sleep | never — solved by design |
| `job_history` DB table | structured logs | we want durable run history |

The skeleton — single process, interval jobs, market-aware, DB-for-state — does
**not** change as any of these come back. That is the "simple now, expand later"
property this foundation exists to guarantee.

## Principles carried forward (detailed in later topics)

The skeleton must not fight these proven patterns; they land in their own topics:

- **Plans are disposable** — execution re-syncs and re-derives from
  broker-confirmed state before deciding anything (#05).
- **One trade per window, sells before buys** (#05).
- **`research` vs `live` mode** — research computes and logs, never submits (#05/#06).
- **Market hours gate execution, never planning** (#05).
- **Idempotent syncs** — re-syncing is always safe (unique keys / upserts) (#02).
- **Jobs are cancellation-safe** — a timed-out job may be dropped mid-flight, so
  syncs/planning must tolerate partial completion and re-run cleanly (#02/#05).

## The trade-off we accepted

Hand-rolling the scheduler means **we own the scheduling code** (drift, panic
recovery, cancellation). For *pure intervals + market-awareness* it is less code
and far more transparent than pulling in `tokio-cron-scheduler`, whose cron
semantics we would not use and whose per-job "skip if active / dual interval"
behaviour we would have to wrap anyway. If that calculus changes, `tokio-cron-scheduler`
is the obvious library to reach for — but the job list and `AppContext` survive the
swap untouched.

## Open threads → later topics

| Topic | Picks up |
|---|---|
| [#01 broker](README.md) | the IBKR seam — every operation `fire` needs, mapped to `rust-ibapi` |
| [#02 data](README.md) | SQLite schema, what we sync, idempotency |
| [#03 strategy](README.md) | contrarian + AI conviction; the AI-as-job runtime question |
| [#04 portfolio & planner](README.md) | ideal portfolio, rebalancing, lifecycle exits |
| [#05 execution](README.md) | order submission, reconciliation, safety gates |
| [#06 settings & runtime](README.md) | exact intervals/config, market hours |
| [#07 web UI](README.md) | Axum + Alpine control plane |
| [#08 MCP](README.md) | the agent / tool surface |
| [#09 backtester](README.md) | replay the planner over history |
| [#10 deployment](README.md) | running it for real, permanence |

## Grounding

Modelled on Sentinel's runtime, read in full: `sentinel/jobs/runner.py`
(the scheduler), `sentinel/jobs/market.py` (market awareness),
`sentinel/jobs/tasks.py` (the job bodies), `sentinel/app.py` (startup wiring),
and `database/main.py:seed_default_job_schedules` (default cadences). The fuller
account lives in
[`../analysis/runtime-and-peripherals.md`](../analysis/runtime-and-peripherals.md)
and [`../analysis/trading-execution.md`](../analysis/trading-execution.md).
fire keeps Sentinel's *shape* and *safety patterns*; it drops the peripheral
machinery that made Sentinel hard to reason about.