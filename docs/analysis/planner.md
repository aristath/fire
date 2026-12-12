# The planner — from ideal projection to trade recommendations

How Sentinel turns "what we believe" (AI ratings) and "what the market is doing" (contrarian signals) into a concrete, lot-aware, fee-aware list of trades — and then chooses the **one** executable plan. This is the decision engine.

Sources: `sentinel/planner/planner.py` (facade), `allocation.py` (`AllocationCalculator`), `rebalance.py` (`RebalanceEngine`), `rebalance_rules.py` (pure rules), `rebalance_cash.py` (funding), `preferences.py`, `analyzer.py` (`PortfolioAnalyzer`).

---

## 1. The `Planner` facade

`planner/planner.py:Planner` composes three engines plus shared services (db, broker, portfolio, currency, settings, `PortfolioValuationService`):

- **`AllocationCalculator`** → the **ideal** portfolio (target weights).
- **`PortfolioAnalyzer`** → the **current** state and a rebalance summary (drift, concentration, risk).
- **`RebalanceEngine`** → **recommendations** (the trades that move current → ideal).

`Planner.get_recommendations()` resolves live state (valuation → positions/cash/total), computes planning inputs (ideal, current, total value, signal bundle), and delegates to `RebalanceEngine.get_recommendations`. `get_recommendations_with_plan()` additionally builds a **long-term plan** (see §7). Models: `TradeRecommendation`, `LongTermPlan`, `LongTermTarget`, `PlannerState`, `PLANNING_HORIZON_MONTHS`.

---

## 2. `AllocationCalculator` — the ideal portfolio

`allocation.py:calculate_ideal_portfolio()` answers *"given what we believe, what should the portfolio look like?"*

1. Load all **active** securities and their stored `ai_research_multiplier`.
2. Compute the contrarian signal (300 days of closes) + effective opportunity score per security (see [strategy-contrarian.md](strategy-contrarian.md)).
3. **Qualifying gate:** a security only receives a target weight if
   `ai_research_multiplier ≥ strategy_ideal_qualifying_threshold` (default **0.65**) **and** `allow_buy`.
   Non-qualifying securities get **no target** — but the rebalance engine still sees them, so it can plan sells/maintenance on legacy holdings.
4. **Weights:** qualifying ratings → `preference_tilt(rating, ai_research_multiplier_strength)` → `normalize_weights`. *The AI rating alone sets long-term weights; price signals never alter them.*
5. **Sleeve label:** `opportunity` if `effective_opportunity_score ≥ strategy_min_opp_score` (default **0.55**), else `core`. A dynamic execution label, not a capital pool.
6. **Caps:** hard `max_position_pct` (default **25%**) applied by water-fill; `target_cash_pct` (default **0** → deploy everything feasible). If the cap + universe size prevent full investment, the remainder is held as cash.

Output: `symbol → target allocation (0..1)`, cached (`planner:allocation_snapshot:v2`, `planner:rebalance_signals:v2`, `planner:allocation_decomposition:v2`).

Optional bounded timing overlays (all off/irrelevant in `fire`): dividend-reinvestment boost, and the forecast-score blend.

---

## 3. `PortfolioAnalyzer` — the current state

Reads live positions + cash, computes current allocations, drift vs ideal, concentration (top-position %, HHI-like measures), and a human-readable rebalance summary. This is what the portfolio APIs and MCP expose.

---

## 4. `RebalanceEngine.get_recommendations` — the full flow

`rebalance.py:get_recommendations(ideal, current, total_value, …)` is the heart. Order of operations:

### 4.1 Setup & data gathering
- `min_trade_value` from settings (default 400 EUR).
- Returns `[]` if `total_value == 0`.
- **Caches the result** (TTL 300s) only for live/DB-backed runs; skips cache for backtest (`as_of_date`) or explicit state.
- Parallel fetch: current quotes, all securities, positions, **250 days of prices** (validated by `PriceValidator` in live mode), FX rates, per-symbol `strategy_state`, latest trades.
- (If enabled — removed in `fire`) loads latest **forecast scores** for a timing blend.

### 4.2 Per-symbol signal + context
For each symbol in `ideal ∪ current`:
- Resolve a price; **skip entirely if price ≤ 0** (no data → no signal, no valuation, no recommendation).
- Compute (or reuse cached) contrarian signal: `opp_score_raw`, memory-boosted `effective_opportunity_score`, `dd252_recent_min`.
- (Removed in `fire`) blend forecast score unless `freefall_block`.
- **Price-anomaly check** (`_check_price_anomaly_closes`) → `trade_blocked` + `block_reason`.
- **Lot classification** (`classify_lot_size`) → `lot_class` (standard/coarse/jumbo), `ticket_pct`, `min_ticket_eur`.
- **Sleeve**: cached, else `opportunity`/`core` by score.
- Assemble `security_data`: price, currency, FX, lot size, `current_qty`, `avg_cost`, `allow_buy`, `allow_sell`, `cooldown_enabled`, `trade_blocked`, lot info, `strategy_state`, and **`is_downgrade`** (`is_explicit_downgrade`: rating ≤ 0.5 **with** a timestamp; never-rated `NULL` is protected).

### 4.3 Planning horizon
`avg_monthly_net_deposit` (from `cash_flows`, rolling) sizes targets against a **projected** portfolio: `planning_total_value = projected_total_value(total, deposit, PLANNING_HORIZON_MONTHS)`. EUR targets are projected forward so upcoming contributions aren't chased as if they were already spent.

### 4.4 `_build_recommendation` — the per-symbol decision
For each symbol, in priority order:

1. **Blocks first:** no security data, price ≤ 0, or `trade_blocked` → no recommendation.
2. **Forced lifecycle exits** (opportunity sleeve only, via `get_forced_opportunity_exit`): a downgrade, a scale-out trigger, a momentum rollover, or a time-stop produces a **forced sell quantity** *even without allocation drift* (see §6).
3. **No meaningful change** (`|delta| < 0.0001` and no forced sell) → none.
4. **Ordinary overweight is NOT a sell.** If `delta < 0` (overweight) with no forced exit → **no recommendation**. Overweight positions are *held*; they become funding sources only after an executable buy is chosen (§5). Lifecycle exits are independent of this.
5. **Tranche intent** (opportunity sleeve, underweight, no forced sell): `desired_tranche_stage(dd252, T1/T2/T3)` decides how deep to ladder in. Event memory: if the current drawdown no longer qualifies but a qualifying dip happened recently and momentum has turned (`cycle_turn == 1`), allow `max(1, recent_stage − 1)`. A buy that **raises** the tranche stage is "deepening into a crash," not churn → exempt from same-side cooldown.
6. **Cooldown** (`_check_cooloff_violation`): opportunity **7d**, core **21d**, same-side **15d** (opposite-side always applies; tranche-raising buys exempt from same-side). Blocked → none.
7. **Permission gates:** underweight buy requires `allow_buy`; any sell requires `allow_sell`.
8. **Quantity & sizing:** convert the EUR gap to local-currency quantity, round to the lot class, and drop trades below `min_trade_value` / the lot minimum. Emit a `TradeRecommendation` with `reason_code`, `priority`, `timing_eligible`, and buy-rank inputs.

### 4.5 Deficit sells
`_get_deficit_sells` — if the portfolio is structurally short (e.g. to raise cash or correct a deficit), generate deficit-fix sells and **prepend** them (replacing any existing sell for the same symbol).

### 4.6 Opportunity buy throttle
`_apply_opportunity_buy_throttle` caps aggressive opportunity buys per cycle: `strategy_max_opportunity_buys_per_cycle` and `strategy_max_new_opportunity_buys_per_cycle` (both default **1**).

### 4.7 `_select_executable_plan` — choosing what actually runs
- Sort **sells** by `−priority`, **buys** by `buy_rank_key`.
- **Timely buys** (`timing_eligible`) + sells → `_apply_cash_constraint` (fund with sells; see §5). If the plan still contains a buy → **assign execution ranks and return** (reset the fallback clock).
- Else, **convergence fallback:** if no timely buy is fundable, check `_fallback_is_due` — a clock persisted in `planner_state` (`fallback_wait_started_at`), `strategy_fallback_wait_days` (default **30**). Once due, try fallback candidates in opportunity/gap order; the first that can be funded in a valid lot becomes a `convergence_fallback` buy. (A candidate that can't be funded doesn't block the next.)
- If nothing is fundable → return **sells only**.
- **`_assign_execution_ranks`:** sells first (by priority), then buys (by rank) — `execution_rank = 1..N`. This rank is what `trading:execute` walks.

The result is cached and returned, sorted by priority.

---

## 5. Funding and cash constraints

`rebalance_cash.py` + `_apply_cash_constraint`: a selected buy must be **funded**. The engine:
- Uses available cash first, then generates **funding sells** from overweight/low-conviction holdings — ranked by a **conviction bias** (`strategy_funding_conviction_bias`) so the *least-convicted* names are sold first.
- Caps funding turnover: `strategy_max_funding_sells_per_cycle` (default **2**) and `strategy_max_funding_turnover_pct` (default **0.12**).
- Respects **cooldowns** when choosing what to sell.
- **Explicit downgrades are the first funding source** (and never-rated names are protected).

This is the "sell-to-fund-buys / opportunity-cost rotation": sell B at highs to buy C at lows, rather than panic-selling a souring name.

---

## 6. The opportunity lifecycle (forced exits)

`rebalance_rules.py:get_forced_opportunity_exit` — the tactical lifecycle the owner explicitly wants to keep. It fires **sells independent of allocation drift**, for holdings labelled `opportunity`:

| Trigger | Condition | Action | Reason code |
|---|---|---|---|
| **Scale-out T1** | gain ≥ **+10%** vs avg cost | sell **30%** | `scaleout_10` |
| **Scale-out T2** | gain ≥ **+18%** | sell another **30%** | `scaleout_18` |
| **Momentum rollover** | `mom20 < mom60` while still green, after a partial scale-out | sell **all** | `exit_momentum` |
| **Time-stop** | held ≥ `strategy_rotation_time_stop_days` (default **90**) without reaching +10% | sell **all** | `time_stop_rotation` |
| **Explicit downgrade** | `is_explicit_downgrade` (rating ≤ 0.5 with timestamp) | sell (also first funding source) | `downgrade` |

Entry laddering uses `desired_tranche_stage(dd252, T1/T2/T3)` (settings `strategy_entry_t1_dd=-0.10`, `t2=-0.16`, `t3=-0.22`): T1 shallow dip, T3 deep. Stage is persisted in `strategy_state` and updated after each confirmed fill (see [trading-execution.md](trading-execution.md)).

---

## 7. The long-term plan

`Planner._build_long_term_plan()` projects **`PLANNING_HORIZON_MONTHS` (12)** months ahead:
- `expected_contributions = avg_monthly_net_deposit × 12`.
- `terminal_value = total_value + contributions`.
- Allocates the budget (cash + contributions + expected sell proceeds) to targets in **whole lots**, greedily minimizing squared error to the model targets.
- Emits a `LongTermTarget` per symbol — a forward-looking deployment map (used by planning APIs / MCP projections).

---

## 8. Recommendation reason codes (summary)

- **Sells:** `downgrade`, `scaleout_10`, `scaleout_18`, `exit_momentum`, `time_stop_rotation`, `deficit`, funding (generated to raise cash).
- **Buys:** `entry_t1` / `entry_t2` / `entry_t3` (dip-tranche entries), `convergence_fallback` (timed-out catch-up buy), core target-fill.

Each carries `priority` (drives sell order) and buy-rank inputs (drive buy order); `_select_executable_plan` collapses these into a single `execution_rank`.

---

## 9. What this means for `fire`

- **The planner is the proven brain and should port faithfully.** The buy-driven design (overweight is never sold; sells fund buys), the lifecycle exits, the tranche laddering, the cooldowns, the funding caps, and the convergence fallback are all deliberate, battle-tested rules — not accidents.
- **It is pure logic over a small set of inputs** (ideal weights, current allocations, signals, positions, settings). In Rust it becomes a deterministic module with no I/O — highly testable against Sentinel's own recommendations (the backtester already replays it).
- **The separation is the point:** `AllocationCalculator` (beliefs → weights) is independent of `RebalanceEngine` (weights + signals → trades). `fire` can keep that split exactly.
- **Complexity to be deliberate about:** the many cooldown/throttle/cap settings are the "too many options" the owner flagged. They're *behaviour*, not noise to delete blindly — but `fire` could expose fewer knobs with sensible defaults while keeping the rules.
- **Forecast coupling is shallow** (a single blended score, gated off in `fire`) — removing the forecasting satellite doesn't destabilize the planner.