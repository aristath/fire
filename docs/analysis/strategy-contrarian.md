# Strategy — the deterministic contrarian signal

How Sentinel decides **when** a security is an attractive buy, from price history alone. This is the "fast brain": purely deterministic, no LLM, no fundamentals — only closes.

Source: `sentinel/strategy/contrarian.py` (read in full). The AI conviction that decides *what* to hold lives in [ai-research-pipeline.md](ai-research-pipeline.md); this signal only supplies **timing** and the **sleeve label**.

---

## 1. Where it's used

`compute_contrarian_signal(closes)` is called by the allocation calculator (`planner/allocation.py:_calculate_signals`) over the last **300 days** of closes per security, and by the backtester. It produces the per-security signal bundle consumed downstream.

---

## 2. `compute_contrarian_signal(closes)`

Requires **≥ 130 closes**; returns `None` otherwise (a security with too little history gets no signal and is treated as uninvestable for opportunity logic).

Given `closes` (oldest → newest), it computes:

| Field | Formula / meaning |
|---|---|
| `last_price` | final close |
| `dd252` | `last/peak252 − 1` — drawdown from the trailing 252-day high (peak252 = max of last 252 closes) |
| `dd252_recent_min` | `recent_dd252_min(closes, window_days=42)` — the **minimum** (deepest) rolling-252 drawdown observed over the last 42 days |
| `rsi14` | `_rsi14(closes)` — Wilder-smoothed 14-period RSI (50.0 if < 15 closes) |
| `mom20/60/120` | `last/close[k] − 1` for k = 20/60/120 days back |
| `vol20` | std-dev of daily log returns over the last 20 days, annualized (`×√252`) |
| `vol_ratio` | `vol20 / vol120` — whether recent volatility is elevated vs the 120-day regime |
| `dip_score` | `clip((abs(dd252) − 0.12) / 0.23, 0, 1)` — depth of the drawdown, mapped to 0..1 |
| `capitulation_score` | `clip((30 − rsi14) / 20, 0, 1)` — oversold contribution (RSI ≤ 10 → 1, RSI ≥ 30 → 0) |
| `cycle_turn` | `1` if `mom20 > mom60 and mom20 > −0.02`, else `0` — short-term momentum has turned up (and isn't still collapsing) |
| `freefall_block` | `1` if `mom20 < −0.12 and vol_ratio > 1.5`, else `0` — active falling knife |
| `opportunity_score_raw` | `0.5·dip + 0.3·capitulation + 0.2·turn` |
| `opp_score` | `0` if `freefall_block`, else `opportunity_score_raw` |
| `core_rank` | `mom120 − 0.5·vol20` — a quality/stability ranking for the core sleeve |

Design intent (from the module + `docs/strategy_contrarian.md`): buy meaningful drawdowns with improving short-term momentum, weighted toward depth and oversold conditions, and **refuse to act while the price is still in freefall**.

### Helper functions

- `_clip(x, lo=0, hi=1)`, `_stdev(xs)` — population std-dev.
- `_rsi14(closes)` — standard Wilder RSI.
- `recent_dd252_min(closes, window_days=42)` — slides a 252-day window over the trailing `window_days`; returns the deepest drawdown in that span (this is the "was there a recent real dip?" measure).
- `classify_lot_size(target_fraction, standard_max=0.08, coarse_max=0.30)` — `standard` if `≤ standard_max`, `coarse` if `≤ coarse_max`, else `jumbo`. (Lot classes drive position sizing in the planner; see [planner.md](planner.md).)

---

## 3. `effective_opportunity_score(...)` — guarded entry memory

The raw `opp_score` is recomputed live every cycle, so a dip that has fully bounced is forgotten. `effective_opportunity_score(raw_opp_score, cycle_turn, freefall_block, recent_dd252_min_value, entry_t1_dd, entry_t3_dd, max_boost)` adds back a **bounded** boost for a security that had a genuine recent dip and has since turned:

```
boost = 0                          if freefall_block, or cycle_turn != 1,
                                    or recent_dd252_min > entry_t1_dd
depth = clip((entry_t1_dd − recent_dd252_min) /
             (entry_t1_dd − entry_t3_dd), 0, 1)
boost = max_boost × (0.4 + 0.6 × depth)      # scaled by how deep the dip was
effective = clip(raw_opp_score + boost, 0, 1)
```

Config (`settings.py`): `strategy_entry_t1_dd = -0.10`, `strategy_entry_t3_dd = -0.22`, `strategy_memory_max_boost = 0.12`, `strategy_entry_memory_days = 45`.

The three entry tranches map to drawdown depth:
- **T1** at `dd252 ≈ -0.10` (shallow dip),
- **T2** at `-0.16`,
- **T3** at `-0.22` (deep dip).

`planner/allocation.py:_build_signal` assembles these into the `SignalBundle` the rebalance engine consumes: `{opportunity_score, effective_opportunity_score, dip_score, capitulation_score, cycle_turn, freefall_block, dd252, dd252_recent_min, rsi14, vol20, mom20, mom60, mom120, core_rank, dividend_reinvestment_score}`.

---

## 4. How the score is consumed

- **Sleeve label:** `opportunity` if `effective_opportunity_score ≥ strategy_min_opp_score` (default **0.55**), else `core`. This is a dynamic execution label — it does **not** change the target weight (weights come only from AI ratings).
- **Buy gating:** the rebalance engine uses the effective score for opportunity-entry timing (dip tranches, cooldowns, the opportunity buy throttle).
- **Funding-sell ranking:** `rebalance_rules.buy_rank_key` and the funding logic use the score + rating to choose which holdings to sell to fund purchases.
- **Forecast blend (removed in `fire`):** when enabled, a forecast score blended into the effective score (`strategy_forecast_timing_weight`, default 0.15). Documented here for completeness; dropped in `fire`.

---

## 5. Why this matters for `fire`

- The signal is **pure and deterministic** — a clean function of closes. It ports to Rust with no external dependencies and no state.
- It is **orthogonal to the AI brain**: the AI sets weights (what/how much), this sets timing (when) and the sleeve label. That separation is worth preserving — it's what lets the system "buy low, sell high" without the LLM second-guessing price action.
- The **entry-memory boost** is the mechanism that makes a bounce still actionable; it's a small, well-bounded rule, not a model.
- The `freefall_block` and cooldowns are part of the **safety model** for unattended trading (don't catch knives, don't over-trade).