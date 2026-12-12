# Trading execution — the autonomous order path

How Sentinel turns a recommendation list into (at most) **one** real order per window, with no human approval. This is the safety-critical subsystem: it is where unattended money actually moves.

Sources: `sentinel/jobs/tasks.py` (`trading_check_markets`, `trading_execute`, `trading_rebalance`, `trading_balance_fix`, `_execute_trade`, `_reconcile_submitted_trade`, `_update_strategy_state_after_execution`, `_execution_order_key`, `_market_executable_recommendations`), `sentinel/security.py` (`Security.buy/sell`).

---

## 1. The trading jobs

| Job | Cadence | Role |
|---|---|---|
| `trading:check_markets` | 30m (open) | **Advisory** — logs which markets/securities are open and which recommendations are actionable. Never submits. |
| `trading:rebalance` | 60m | **Advisory** — logs drift and recommendations if the portfolio needs rebalancing. Never submits. |
| `trading:execute` | 30m closed / **15m open** | **The only job that submits orders** (live mode only). |
| `trading:balance_fix` | 15m | Housekeeping — converts from positive currency balances to clear any negative balance (avoids margin/interest charges). |

Execution is therefore **gated by mode and market hours**: only `trading:execute` places orders, only in `live` mode, and only for securities whose market is open.

---

## 2. `trading_execute` — the exact flow

```
trading_execute(broker, db, planner, portfolio):
  0. if not broker.connected                         → skip
  1. mode = settings.trading_mode ; is_live = (mode == "live")
  2. sync_portfolio(portfolio)                        ← fresh positions/cash
     sync_trades(db, broker)                          ← fresh trade history
  3. if not _reconcile_submitted_trade(db):           ← is the last order filled?
        log "awaiting broker confirmation" ; return   ← WAIT, do not plan
  4. if is_live and broker.has_pending_orders()       → skip
  5. cache_clear("quotes:") ; invalidate_planner_cache()   ← discard ALL cached inputs
  6. open_symbols = get_open_market_symbols(broker, db)
     if none                                          → skip
  7. recommendations = planner.get_recommendations(track_fallback_state=is_live)
     if none                                          → return
  8. actionable = _market_executable_recommendations(recommendations, open_symbols)
     if none                                          → return
  9. next_trade = min(actionable, key=_execution_order_key)
 10. if not is_live:
        log "would BUY/SELL …" ; return               ← research mode: never submits
 11. order_id = _execute_trade(broker, next_trade)    ← submit ONE order
     if not order_id                                  → return
 12. set_planner_state(SUBMITTED_TRADE_STATE_KEY, {order_id, submitted_at, recommendation})
 13. invalidate_planner_cache()
```

The design principle, straight from the docstring: **"Plans are disposable."** Every window re-syncs account state, reconciles the previous order, **discards all cached inputs**, and re-plans from broker-confirmed reality. It never assumes an order filled just because it was submitted, and it never trusts a stale plan.

---

## 3. Research vs live mode

`settings.trading_mode` is the master switch:

- **`research`** (the default) — the full pipeline runs (sync, plan, reconcile, pick the next trade), but step 10 **logs what would happen and returns**. No order is ever submitted. This is how the strategy is observed and tuned without risk.
- **`live`** — step 11 submits the order. The fallback-wait clock is also only tracked in live mode (`track_fallback_state=is_live`).

This is the single most important safety property for `fire`: the entire decision path is exercised in `research` before any real money moves.

---

## 4. Ordering — sells before buys

Two functions enforce the ordering:

- **`_market_executable_recommendations(recs, open_symbols)`** — take **sells** if any exist; otherwise all recommendations. Then keep only those whose symbol's market is **open**. (Buys are only considered when no sells remain.)
- **`_execution_order_key(rec)`** — order by the planner's explicit `execution_rank` when present; deterministic legacy fallback otherwise (sells first by `−priority`, then buys by `buy_rank_key`).

`next_trade = min(actionable, key=_execution_order_key)` picks the single highest-ranked executable trade. Because the planner already ranks sells ahead of buys (`_assign_execution_ranks`), and `_market_executable_recommendations` prefers sells, **a buy can never execute while a planned sell is outstanding** — sell proceeds must complete and be re-synced before they can fund purchases.

---

## 5. Submitting — `_execute_trade`

Loads the `Security` for the symbol and calls `security.sell(quantity)` or `security.buy(quantity)`, returning the broker **order id** (or `None` on failure). The order id is what reconciliation keys on.

---

## 6. Reconciliation — `_reconcile_submitted_trade`

After submitting, the order id + recommendation + timestamp are persisted in `planner_state` under `SUBMITTED_TRADE_STATE_KEY`. On the **next** execution window, before planning anything:

1. Read the submitted state. If absent → nothing pending, proceed.
2. Look for the order in broker **trade history** (match `raw_data.order_id`).
3. **Found** → the fill is real:
   - compute `executed_at` (max), `filled_quantity` (sum), and a quantity-weighted `executed_price`;
   - call `_update_strategy_state_after_execution` (see §7);
   - delete the submitted state; log "Confirmed broker fill".
4. **Not found, within grace** (`max(60, interval × 2 × 60)` seconds, from the `trading:execute` schedule) → return `False`; execution **waits** (no new trade is planned until the prior one resolves).
5. **Not found, past grace** → log a warning and **release the stale submission** (delete state), so a lost order can't block the system forever.

This is the mechanism that makes "submit at most one trade per window" safe: the system will not stack a second order on top of an unconfirmed first one, and it will not assume a fill that never happened.

---

## 7. Lifecycle state after a fill — `_update_strategy_state_after_execution`

Once a fill is confirmed, per-symbol `strategy_state` is updated so the planner's lifecycle rules have correct memory:

- **Buy:** set `tranche_stage` (from the `entry_tN` reason code), `last_entry_price` (the weighted fill price), `last_entry_ts`; **reset** the `fallback_wait_started_at` clock (a buy means convergence is no longer stuck).
- **Sell:** advance `scaleout_stage` (`scaleout_10` → 1, `scaleout_18` → 2); on `exit_momentum` or `time_stop_rotation`, set `last_rotation_ts` and **reset** `tranche_stage` and `scaleout_stage` to 0 (the opportunity position is closed).

This is how the system remembers "we already scaled out T1" or "this was a T2 entry" across windows — the durable memory the otherwise-stateless planner needs.

---

## 8. The safety model, consolidated

For `fire`, which keeps **no human-in-the-loop trading**, these guards are the load-bearing wall:

1. **Mode gate** — `research` never submits; only `live` does.
2. **Connection gate** — no broker connection → no execution.
3. **Market-hours gate** — only open-market securities execute (planning is never gated).
4. **Fresh-state gate** — re-sync + reconcile + discard caches before every decision.
5. **One-trade-per-window** — submit one, then wait for broker confirmation.
6. **Sells-before-buys** — no buy while a sell is outstanding; proceeds fund buys only after fills re-sync.
7. **Pending-orders gate** — live mode skips if the broker already has pending orders.
8. **Planner-level blocks** — `allow_buy`/`allow_sell`, `trade_blocked` (price anomaly), cooldowns, lot minimums, `min_trade_value`, funding caps.
9. **Grace-window release** — a lost order can't deadlock the system.
10. **Backtester isolation** — simulation runs against an in-memory DB copy; the real database is never touched.

---

## 9. What this means for `fire`

- **This subsystem should port faithfully.** It is the embodiment of "autonomous but safe." The disposable-plan / reconcile-before-replan / one-trade-per-window discipline is exactly what makes unattended trading acceptable.
- **The broker seam is again the boundary.** `_execute_trade` and `Security.buy/sell` are the only places orders leave the app; `fire` re-plumbs those to IBKR's order API (via `rust-ibapi`). Everything above (planning, ranking, reconciliation logic) is broker-agnostic.
- **Reconciliation is IBKR-shaped, not Tradernet-shaped.** Matching fills by `raw_data.order_id` against broker trade history generalizes, but the *exact* way IBKR reports order state (TWS API order statuses, fills, commissions) must be mapped — this is part of the data-migration risk noted in [broker-and-data.md](broker-and-data.md).
- **`research` mode is non-negotiable to keep.** It is how `fire` can be observed and trusted before going live, and it costs nothing to preserve.