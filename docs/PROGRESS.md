# fire — Progress & State

A record of what has been built, what has been **proven**, and what remains —
written so the project can be picked up cold (by its owner or a future session)
without re-deriving context.

> Last updated: **2026-12-12**.

## What fire is

An autonomous FIRE / retirement investment manager for a single IBKR account. A
ground-up **Rust** rewrite of a strategy proven over ~2 years in the Sentinel app
(Python/FastAPI, TraderNet/Freedom24), re-plumbed to IBKR. The owner curates the
universe and deposits monthly; the app researches, plans, and trades with **no
human-in-the-loop approval**.

## Locked decisions

| Decision | Choice | Why |
|---|---|---|
| Language | **Rust** | Compile-time correctness for unattended money |
| Broker library | **`ibapi` (wboayue/rust-ibapi) v6.2** | Mature, async/Tokio, full TWS API coverage |
| Database | **SQLite** | Embedded, single file, no daemon; covers ledger + time-series |
| Strategy | **Port Sentinel's (proven)** | ~2 years real operation; not redesigned |
| Broker | **IBKR via TWS API through IB Gateway** | Owner switched to IBKR; TWS API is the capable path |
| Web UI | **Axum + Alpine.js** | Lightweight, no build step |
| Auth stack | **ibg-controller (Dockerized)** | Purpose-built for unattended Gateway login |
| Forecasting satellite | **Cut** | The strategy is independent of it |
| MCP server | **Must-have** | (to be built) |

Full rationale lives in [`analysis/`](analysis/) and [`design/`](design/).

## What is built

### 1. Sentinel functional analysis — ✅ done
[`analysis/`](analysis/) (7 docs). A descriptive, code-grounded spec of what
Sentinel actually does: architecture, the two brains (AI conviction + contrarian
timing), ideal portfolio, planner, trading execution, AI research pipeline,
runtime/peripherals, and the safety model. This is the source of truth for the
port. **Read these before re-deriving anything.**

### 2. Authentication design — ✅ done & proven
[`design/authentication.md`](design/authentication.md). Why headless unattended
IBKR login is hard, and the design that solves it. **Validated against a live
account on 2026-12-12.**

### 3. IB Gateway auth stack — ✅ built & validated
[`../deploy/ib-gateway/`](../deploy/ib-gateway/). A Dockerized ibg-controller +
IB Gateway that logs in unattended (credentials + self-computed TOTP) and keeps
the session alive through the weekly re-auth.

### 4. fire core (Rust) — ✅ first cut
[`../src/main.rs`](../src/main.rs). Connects to a running IB Gateway and reads the
**account summary + positions** (read-only; places no orders). Compiles against
`ibapi 6.2`.

### 5. Tooling — ✅
- [`../scripts/fetch_ibkr_docs.py`](../scripts/fetch_ibkr_docs.py) — mirrors the
  IBKR TWS API docs (474 pages in [`IBKR/`](IBKR/)).
- [`../scripts/ga_decode.py`](../scripts/ga_decode.py) — extracts a TOTP secret
  from a Google Authenticator "Export accounts" QR. **The key that unlocked
  unattended auth.**

## The milestone: unattended live auth, proven

**2026-12-12** — the hardest, riskiest part of the project was validated
end-to-end on a **live** account:

1. The TOTP secret was extracted from the owner's **Google Authenticator export**
   (IBKR generates the secret at enrolment but never re-displays it; GA's *Export
   accounts* does) using `scripts/ga_decode.py`, and **cryptographically verified**
   against a live code from the owner's phone.
2. `ibg-controller` logged into live IBKR **unattended**: the controller typed the
   credentials, then completed 2FA by *computing* the TOTP code from the stored
   secret (`Enter Mobile Authenticator app code` → `2FA handled successfully`).
3. The Gateway reached `MONITORING` with `api_port_open: true`.
4. `fire` connected to the live API and read the real account — account summary
   and live positions — proving auth works and the API can see the owner's
   securities.

**What this proves:** the entire authentication chain works with zero human
intervention. Everything else now builds on verified ground rather than assumption.

**What is NOT yet proven:** *permanence* — letting the stack sit through a Sunday
so the weekly TOTP re-auth fires unattended. That observation is pending (below).

## What is next

### Immediate (foundation)
- [ ] **Permanence proof:** run the stack across a Sunday → Monday boundary and
      confirm the weekly re-auth fires automatically (`last_auth_success_ts`
      advances, health stays green). This is the difference between "logs in once"
      and "runs forever."
- [ ] Cleanup: remove `CONTROLLER_DEBUG=1` from `.env`; delete the GA-export QR
      screenshot once the secret is safely in `.env`.

### The app (on top of the proven foundation)
The trading brain and everything around it — ported from Sentinel, re-expressed
in Rust:

- [ ] **SQLite schema** + data sync (positions, trades, cash flows, dividends,
      prices, FX, metadata). Driver choice open (rusqlite vs sqlx).
- [ ] **Broker layer** behind a clean seam — the IBKR re-plumb point that maps to
      Sentinel's `Broker` interface.
- [ ] **Strategy engine:** contrarian opportunity score + AI research conviction →
      ideal portfolio.
- [ ] **Planner:** lot-aware, fee-aware, buy-driven rebalancing with lifecycle
      exits (scale-out, momentum rollover, time-stop).
- [ ] **Trading execution:** one trade per window, sells-before-buys, re-plan from
      broker-confirmed state, safety gates.
- [ ] **Web UI** (Axum + Alpine): control plane for session health, universe
      curation, settings.
- [ ] **MCP server** (must-have).
- [ ] **Backtester:** replay the real planner against historical data — the
      validation tool for the rewrite.

### Open scope questions (owner decides, one at a time)
1. **Task runtime:** keep Sentinel's editable folder-task flexibility, or collapse
   to a fixed weekly AI pipeline?
2. **Settings surface:** ~60 keys → expose fewer behind better defaults?
3. **Peripheral subtraction:** how much of mem0 accumulation, macro-bucket
   tracking, and the general runtime to keep?
4. **SQLite driver:** rusqlite vs sqlx.

## Honest state

- **Proven:** unattended live authentication (the hard part); read-only
  account/positions visibility.
- **Not built:** the entire trading brain, database, UI, and MCP server. `fire`
  today connects and reads; it does not yet analyze, plan, or trade.
- **Risk posture:** the auth stack is unofficial and drives Gateway's GUI; it is
  version-pinned but brittle to IBKR changes. The account is live. Treat the
  foundation as *validated but still unofficial*.