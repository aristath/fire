# Removing a security from the universe

**Status:** implemented.

## Purpose

The universe is curated by hand, so leaving a name must be a hand action too.
A security's detail modal has a **Remove** section at the bottom. The
confirmation requires the user to **physically type `DELETE`** — only then
does the action unlock. What it does is decided by one question: do we
still hold it?

- **Flat** — the row is deleted immediately.
- **Held** — the position is dumped in full first, then the row is deleted.

## The exit

Removing a held security does not go through the planner. It is an
immediate liquidation owned by the executor:

1. The row is flagged `securities.exiting = 1`. Any pending manual intent
   on the name is dropped with it.
2. The executor's window gate is cleared, so the sell goes out on the next
   executor tick (≈60 s), not at the next scheduled window.
3. The executor sells **the exact held quantity** — odd lot included,
   bypassing the minimum trade value. "Dump it all now" is the point;
   flooring to the size increment could leave dust that never clears and
   would keep the row alive forever.
4. On the fill, the executor hard-deletes the security: the `watchlist`
   and `securities` rows plus every live-state table keyed by conid
   (`planner_plan`, `planner_sells`, `position_state`, `prices`).

Until the fill lands, the row stays visible in the UI with an `exit`
badge; the Buy/Sell buttons are disabled. If the market is closed, the
order defers and retries each tick. In research mode no order is sent —
the exit waits, like every other trade, for the live switch.

## Hard gates that survive

- **`allow_sell = 0` blocks removal of a held position.** The endpoint
  refuses with 409 and the executor refuses to force a blocked exit
  (it logs a warning instead). The switch stays the hard gate it
  always was; re-enable sells first if you really mean it.
- **Research/live** still gates the order at the broker seam.

## What removal does not delete

Trades, price history, and NAV history keep their conid-keyed records.
A re-added conid starts fresh: the AI pipelines repopulate conviction,
timing, and opportunity on their next runs.

## Why only-when-flat matters

Two jobs would resurrect a deleted row while the broker still reports
the position: broker sync maps holdings by (symbol, exchange), and the
securities sync upserts the details of every broker-reported position.
Deleting a held row would leave the app blind to a real holding until
one of them silently re-created it. The flag-then-fill flow keeps
exactly one source of truth at all times.

## Where the code lives

- `src/securities.rs` — the `exiting` flag, `pending_exits`,
  `mark_exiting`, and `remove_security`.
- `src/planner/job.rs` — exiting names are excluded from the plan
  entirely: no buys, no rebalancing sells, no weight.
- `src/executor.rs` — exits jump the queue (`pick_trade_with_exits`),
  sell the exact position, and delete the row on fill.
- `src/web/securities.rs` — `POST /api/securities/{conid}/remove`.
- `web/index.html` — the modal's Remove section, the typed-`DELETE`
  confirmation, and the `exit` badge on the table row.
