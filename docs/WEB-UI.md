# fire — Web UI

The control plane: one page, served by fire itself, where the owner watches the
plan, curates the universe, and configures everything. Local-only by design —
no build step, no framework toolchain, no authentication (the app runs on a
machine only the owner controls).

## What it is

- **Axum + Alpine.js**, a single HTML page embedded into the binary at compile
  time ([`../web/index.html`](../web/index.html) → `include_str!` in
  [`../src/web/mod.rs`](../src/web/mod.rs)). No build step: edit the file,
  rebuild, done.
- Served at the `web_addr` setting — default **`http://127.0.0.1:8090`**,
  localhost unless you point it elsewhere.
- **Catppuccin themes**: `system` (follows the OS), `latte` (light), `mocha`
  (dark). The stored theme is substituted server-side before first paint, so
  there is no flash.
- **Live-updating**: the page refreshes itself on the `ui_refresh_seconds`
  interval (default 30 s, capped at one day).
- Everything renders in **EUR** (the display currency); non-EUR values are
  converted with the synced FX rates.

## The cards

| Card | What it shows |
| --- | --- |
| **FIRE plan** | the feasibility projection: current value, monthly deposit, expenses, inflation, return — and the years-to-FIRE it implies (25× expenses multiple) |
| **Plan** | the planner's current output: buys with reasons and badges in execution order, planned sells with EUR value and share of the holding, the executed-trades ledger, cash and budget, the **next trade** and a countdown to the next executor window; its settings modal holds the ideal-portfolio parameters, the planner interval, minimum trade value, steer decay, the executor window, and every planner tuning parameter (position limits, entry tranches, scale-outs, cooloffs, funding rules, fees, steer steps, priority and data-safety thresholds), each with an inline explanation |
| **Securities** | the universe table: identity, position state, price (marked with its source — the broker feed or fire's stored price), sparkline, weight, judgment scores, per-security buy/sell switches, venue override, and the manual buy/sell intent nudge; clicking a symbol opens the detail modal (position, judgments, reference data); the search box adds securities from IBKR's contract search to the watchlist |
| **Stats** | extended account metrics — NAV, cash, unrealized P&L, invested value, yearly and today's P&L — and the pipeline currently running |
| **Settings** *(modal)* | every configurable value, in plain text by explicit choice: App (paths, binaries, addresses), IBKR gateway & API (credentials, servers, read-only, master client id, controller debug), Data feeds (dormant EODHD/Flex keys), Broker sync (interval) |
| **Pipelines** *(modal)* | the pipeline manager, opened from the Pipelines button: each pipeline's schedule (enabled, run every, stale after), the judgment it saves, the data exposed to the agent, and its prompt template |

The trading-mode switch (research/live) lives in the UI too — it is the software
lock between the plan and the market; see
[`../src/settings.rs`](../src/settings.rs) and the broker seam's enforcement in
[`../src/broker/`](../src/broker/).

## Manual intent nudge

The **Steer** column of each security row shows `[-] NUMBER [+]`. One click:

- **+** adds `+1.0` to the security’s manual bias and raises its timing and
  target weight for the current plan.
- **−** adds `-1.0`, lowers them, and queues a trim of about 10% of the
  position.

The number between the buttons is the raw signed bias (`0` when neutral).
The **Weight** column shows the steered ideal — what the planner actually
targets. Raw targets are `AI ideal + decayed bias × 1%`, then renormalized
so the column always sums to the investable share: steered names keep their
raw target and the unsteered names absorb the difference pro-rata (steering
one name down raises the others slightly). The ▲▼ diff is measured
against the steered target; the pure AI ideal remains visible in the
detail modal.

The bias is stored in `securities.manual_bias` and `manual_bias_at`. It does
not overwrite the AI’s conviction, timing, opportunity, or ideal-weight
fields. The planner reads the decayed bias when it builds a plan.

The decay horizon is **5 months** by default and configurable from **1 to 24
months** in Plan settings (`Steer decay (months)`). Every click resets the
decay clock. Full mechanics, guardrails, and the fee rationale are in
[`design/manual-intent.md`](design/manual-intent.md).

The minimum trade value applies to every buy and sell path, so a nudge that
would produce a trade below the configured minimum is not planned. A manual
buy may be funded from sellable, non-overweight holdings; securities with
sells disabled are never touched.

## Removing a security

In a security's detail modal, the bottom **Remove** section has a
**Remove from universe…** button. Clicking it reveals a confirmation that
must be **physically typed: `DELETE`** — only then does the *Sell & delete*
button unlock:

- **Not held** — the security is deleted from the universe immediately.
- **Held** — the full position is sold first ("dump it all now": the exact
  quantity, bypassing the minimum trade value), and the row is deleted
  when the fill lands. Until then the table row shows an `exit` badge.

A held security with **sells disabled cannot be removed** — re-enable
sells first. Full mechanics are in
[`design/removing-securities.md`](design/removing-securities.md).

## Planner parameters

The Plan settings modal (the cog on the Plan card) exposes every planner
threshold as a table row: label, input, and a plain-language explanation of
what the setting does. Groups: **Ideal portfolio** (conviction gate, spread,
max per name, cash hold), **Schedule & minimums** (replan interval, executor
window, minimum trade, steer decay), **Buys & position limits** (max position,
opportunity threshold, entry-tranche drawdowns, add-on/core gates, lot sizes,
coarse-lot stacking, opportunity buy counts), **Sells & exits** (scale-out
gains and tranche size, time stop, fallback wait), **Cooldowns**, **Funding**
(per-position sale cap, conviction floor and bias, cash buffer), **Fees**,
**Steer** (timing/weight/trim steps per click), and **Priority & data safety**
(score weight in execution order, deposit horizon, price-anomaly guard).

All of them persist as `planner_*` settings keys and are read by the planner on
every run, so changes apply to the next plan without a restart. Fraction-valued
settings (lot sizes, funding cap, fee %, steer steps) are shown in the UI as
percentages. Mathematical neutrals (the 0.5 default for missing scores, float
epsilons) are not exposed — they are not tunable limits.

## The JSON API

Every card is a consumer of these endpoints (all under the same Axum server):

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/` | GET | the page (theme substituted, `no-store`) |
| `/api/securities` | GET | the universe table payload: rows, cash, sync time, live/FX errors |
| `/api/securities/{conid}/switches` | PUT | allow_buy / allow_sell |
| `/api/securities/{conid}/venue` | PUT | venue override (exchange code, or null to clear) |
| `/api/securities/{conid}/intent` | POST | `{"side": "buy"\|"sell"}` — nudges the security's manual bias ±1.0, which the planner decays over time and applies to weight and timing |
| `/api/search?q=` | GET | IBKR contract search (broker-backed, ≥2 characters; broker errors come back inside the payload, not as HTTP failures) |
| `/api/watchlist` | GET / POST | list watchlist conids / add a security |
| `/api/fire` | GET / PUT | FIRE projection (live valuation included) / save the inputs |
| `/api/performance` | GET | money-weighted annual return (computed from the daily NAV history) and the extended account metrics in EUR |
| `/api/sync` | GET / PUT | broker sync interval (minutes) |
| `/api/plan` | GET | the plan: buys, sells, trades, cash, budget, next trade, `next_window_at` |
| `/api/planner` | GET / PUT | planner interval (value + unit), minimum trade value, steer decay months |
| `/api/planner/params` | GET / PUT | every planner tuning parameter as one JSON object (`PlanParams`); PUT validates ranges and persists each field to its settings key |
| `/api/executor` | GET / PUT | executor window in minutes (validated 1..=1440) |
| `/api/ideal` | GET / PUT | ideal-portfolio parameters (threshold, strength, max cap, cash mode/value) |
| `/api/config` | GET / PUT | the eighteen config keys (`config::ALL_KEYS`) |
| `/api/trading-mode` | GET / PUT | `research` \| `live` |
| `/api/ui` | GET / PUT | theme + refresh seconds |
| `/api/pipelines` | GET | every pipeline definition with its last run |
| `/api/pipelines/running` | GET | the security a pipeline session is working on right now (or null) |
| `/api/pipelines/{id}` | PUT | update a pipeline definition (column names validated) |
| `/api/pipelines/{id}/run` | POST | clear `last_run_at` — the manager runs it on its next tick |

Pipeline management semantics are documented in [`PIPELINES.md`](PIPELINES.md).

## Operational notes

- **Broker-backed endpoints** (search, live valuations) open their own TWS API
  connections with client ids **110–119** (a rotating pool of ten), distinct
  from the jobs' ids.
  A dead gateway degrades those endpoints (errors inside the payload), it does
  not take the page down.
- **Secrets render unmasked** in the settings card — deliberate, recorded in
  [`design/config-and-secrets.md`](design/config-and-secrets.md): the app is
  local-only and the owner waived confidentiality at rest and in the UI. Do not
  "fix" this by adding masking.
- The database is opened **read-only** for pure reads and with a busy timeout
  for writes; a missing or corrupt database fails endpoints individually rather
  than crashing the server.
