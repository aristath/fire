# Manual intent nudge

**Status:** implemented.

## Purpose

The AI pipelines own the default plan. They decide what to hold and when to
act. Sometimes the owner disagrees *right now*: a news item, a thesis, or a
private judgment says a name deserves more or less attention today than the
AI currently thinks. The manual intent nudge is a short-lived, per-security
overlay for exactly that case.

It is deliberately not a permanent target. The owner does not type a weight
and the AI does not store a new belief. Instead the UI's **Steer** column
offers a `[-] NUMBER [+]` control per security, and each click nudges the
planner by one step.
The nudge then decays back to zero over a configurable horizon, after which
the AI-only plan is fully in control again.

## Data model

The overlay is separate from the AI’s own judgments:

- `securities.manual_bias` — signed bias, `+1.0` per buy click, `-1.0` per
  sell click. Clicks accumulate.
- `securities.manual_bias_at` — Unix timestamp of the most recent click. It
  resets the decay clock.

Nothing in `conviction_score`, `timing_score`, `opportunity_score`, or
`conviction_ideal_weight` changes. Those remain the AI’s numbers; the nudge
is read only when the planner is computing a plan.

## Redistribution

Steered targets are a portfolio, not independent numbers. After each
name's raw target is computed (`AI ideal + decayed bias x 1%`, floored
at 0), the weights are renormalized so they always sum to the
investable share (the sum of the AI ideals):

- the steered names keep exactly their raw targets;
- the freed (or required) weight is absorbed by the **unsteered**
  names, pro-rata to their current targets — steering TSFA down raises
  every other name's target slightly; steering up shrinks them.

If every name is steered there is no reservoir and the raw targets
stand (the sum can then differ from the investable share). The planner
and the UI both call this one function (`steered_weights`), so the
displayed weights are always exactly what the planner targets.

## Decay

The effective bias at plan time is:

```text
decayed_bias =
    manual_bias * clamp(1 - age / horizon, 0, 1)
```

- `age` is seconds since `manual_bias_at`.
- `horizon` is `planner_manual_decay_months * 30 * 24 * 60 * 60`.
- The horizon defaults to **5 months** and is configurable from **1 to 24
  months** in Plan settings.

Each click tops the bias up and restarts the clock. The UI shows the raw
signed bias (for example `+3` or `-1`); the planner uses the decayed value.

## What one click does

### Buy

A positive bias changes three things:

1. **Timing:** `timing + bias * manual_timing_step` (default 0.05), clamped
   to `0..1`.
2. **Target weight:** `ideal_weight + bias * manual_weight_step` (default
   0.01), floored at `0`. Each click adds one percentage point by default.
3. **Eligibility:** a positive bias marks the buy as manual. Manual buys
   bypass:
   - the opportunity-sleeve tranche gate,
   - the recent-trade cooldown,
   - the opportunity-buy throttle.

   They still respect:
   - `allow_buy`,
   - the hard per-name position cap (default 25% of the portfolio),
   - the minimum trade value,
   - available cash and funding rules.

A manual buy is also protected from being sold to fund something else while
the bias is positive.

### Sell

A negative bias mirrors the buy side:

1. **Timing:** `timing + bias * manual_timing_step` (default 0.05), clamped
   to `0..1`.
2. **Target weight:** `ideal_weight + bias * manual_weight_step` (default
   0.01), floored at `0`.
3. **Trim:** a sell click queues one trim of **10% of the current position**
   (`manual_sell_step`, default 0.10), not a fixed share count and not a
   permanent weight. A manual sell fill
   consumes one queued trim, so repeated clicks queue repeated trims.

A manual sell still requires `allow_sell`. If sells are disabled for a
security, the `−` button does nothing to the plan.

## Funding a manual buy

A manual buy may be funded from holdings that are not overweight. The
candidates are ranked by overweight first and then by conviction, so the least
convincing holdings are sold first. A holding can only be used if:

- it is sellable,
- the planned sell meets the minimum trade value,
- the sell stays within **12% of that position** (`planner_max_funding_position_pct`,
  default 0.12) — the per-security cap applies to every funding sell, manual
  or not. There is no limit on how many positions may fund a buy, and no
  portfolio-level turnover cap.

This is the “sell something to buy something clearly better” case. It does
not relax the hard `allow_sell` gate: a security with sells disabled can
never be used as a funding source.

## Minimum trade value

The minimum trade value applies to every trade path:

- buys,
- manual buys,
- funding-rotation sells,
- forced sells (scale-out, momentum rollover, time stop),
- manual sells,
- cash-deficit repair sells.

This prevents uneconomical trades whose fee is a large share of the trade
value. On IBKR’s tiered plan the per-order minimum dominates small trades, so
a sell below the configured minimum is not planned even if it would raise
cash. The default minimum is **€300**; it is adjustable in Plan settings.

## UI and API

- **Securities table:** the Steer column — `[-] NUMBER [+]` per security,
  where the number is the raw signed bias (`0` when neutral). The Weight
  column shows the **steered ideal** (the redistributed target, the same
  numbers the planner uses); the ▲▼ diff is measured against it. The pure
  AI ideal remains visible in the detail modal.
- **Plan settings:** `Manual decay months` (1..24, default 5).
- **JSON API:** `POST /api/securities/{conid}/intent` with
  `{"side": "buy" | "sell"}`.

## Where the code lives

- `src/securities.rs` — `manual_bias` storage and the nudge/consume helpers.
- `src/planner/constants.rs` — the step defaults and the default decay
  horizon; the steps themselves are `planner_*` settings, editable in Plan
  settings.
- `src/planner/job.rs` — applies the decayed bias to timing and target
  weight when building entries.
- `src/planner/logic.rs` — manual buy/sell paths, funding selection, and the
  minimum-trade guard.
- `src/web/securities.rs` — the intent endpoint and the row payload.
- `web/index.html` — the buttons, badge, and the decay setting.

## Why this shape

- **It is not a permanent override.** The AI’s numbers stay authoritative;
  the nudge fades back to them.
- **It is not a direct order.** It changes the *plan*, and the plan still
  goes through cash, caps, cooldowns (where applicable), and the
  research/live switch.
- **It is easy to reason about.** One click, one step, one visible decay
  clock.
