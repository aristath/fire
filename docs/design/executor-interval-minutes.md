# Executor interval in minutes — proposal

Status: implemented.

## Intent

The trade window is configurable, in minutes, and the plan card exposes it.
The key is `executor_interval_minutes`; the default is 30. The old
`executor_interval_hours` key and its constant go away with it.

Nothing else about execution changes: one trade per window, sells before
buys, the market-hours gate, the fill confirmation, the research-mode
refusal.

## Current state (verified in `src/executor.rs`, `src/web.rs`, `src/main.rs`)

- `executor_interval_hours` (default 24) is read by the job body each tick:
  `interval = hours * 3600`, due when `now - last_run >= interval`.
  A window is consumed when a trade is attempted (placed, or research-
  refused); market-closed deferrals and failures do not consume it.
- The job ticks every 60 s regardless, so a closed market retries inside
  the minute.
- The plan card already owns a configurable clock of exactly this shape:
  the planner interval, with its own endpoint (`GET/PUT /api/planner`),
  door validation, and a read-only fallback to defaults. The executor
  window gets the same shape.
- The heartbeat line (`src/main.rs:213`) hardcodes `planner_plan (24h),
  executor (24h)` — already wrong for the planner (the live setting is 30
  seconds) and about to be wrong for the executor.
- No stored `executor_interval_hours` row exists in the live database; the
  prune below is a no-op there and a safety net elsewhere.

## Changes

1. **Key and default.** `executor.rs` defines `INTERVAL_MINUTES =
   "executor_interval_minutes"` and `DEFAULT_INTERVAL_MINUTES: i64 = 30`.
   The window is `minutes * 60`. `INTERVAL_HOURS` and
   `DEFAULT_INTERVAL_HOURS` are deleted.
2. **Read-side hardening.** The job reads the key through a small parsed
   helper: a missing, unparseable or out-of-range value reads as the
   default, so a hand-edited database cannot widen the window to one
   trade per tick. `0` is not a valid minutes value (the planner's
   startup-only meaning does not carry over: an executor window of zero
   would mean "every tick").
3. **Prune.** `executor::prune_removed_settings` deletes any stored
   `executor_interval_hours` row, called from boot next to the planner's
   prune.
4. **Door.** `GET/PUT /api/executor` mirrors `/api/planner`: GET serves the
   stored value with the default as fallback; PUT validates
   `1..=1440` (one minute to one day) and refuses anything else, echoing
   back the stored clock. Validation lives at the door, not in the math.
5. **UI.** The plan card gains one input, “Trade window min”,
   beside the replan controls, saving through the new endpoint. The
   settings card is untouched: like the planner interval, this key is not
   part of `config::ALL_KEYS`.
6. **Heartbeat.** The hardcoded `(24h)` labels become "(configurable)":
   the planner clock and the executor window are both user-chosen, so a
   fixed number in that line is a lie.
7. **Tests.** A pure `window_due(last, now, minutes)` extracted from the
   job body, pinned for fresh, elapsed, pending and invalid values; the
   door's accept/refuse/echo path; the prune's idempotence.

## Out of scope

- The fill timeout (`executor_fill_timeout_secs`, seconds) stays as is.
- One trade per window, the sells-first rule, the market-hours gate, the
  fill confirmation and the research switch are untouched.
- The planner interval and its 30-second live setting are untouched.

## Verification

- Worktree, test-first, the usual review loop until two clean reviews.
- Live: set 30 through the UI, confirm the stored row and the echoed value;
  confirm the heartbeat line; confirm an out-of-range PUT is refused.

## Risk

A 30-minute window drains a 3-trade plan in about an hour and a half when
markets are open, instead of three days. That is the point of the change,
but it makes the one-trade-per-window cadence — the throttle fire inherited
with the port — much less of a brake in practice. The market-hours gate still
defers closed
sessions without consuming a window.
