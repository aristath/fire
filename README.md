# fire

An autonomous FIRE / retirement investment manager for a single **Interactive
Brokers (IBKR)** account. You curate the universe of securities and deposit
monthly; the app researches, plans, and executes trades — **no human-in-the-loop
approval** — running unattended on a headless machine.

It is a ground-up **Rust** rewrite of a strategy proven over ~2 years of real
operation, re-plumbed from TraderNet/Freedom24 to IBKR.

> **Status (2026-12-22).** Unattended IBKR authentication was validated
> against a live account on 2026-12-12 — see
> [docs/design/authentication.md](docs/design/authentication.md). The full
> application is in the tree: broker sync, AI research pipelines, the
> contrarian signal, the ideal portfolio, the planner, the executor, the web
> UI, and an MCP server. Trading is gated by the research/live switch
> (`trading_mode`), which defaults to research.

## The strategy in one line

*Buy low, sell high* — on a hand-curated universe of decade-horizon names, where
AI research supplies long-term conviction (what to hold, and how much) and a
deterministic contrarian score plus a daily timing judgment supply the moment
(when to act). The human's only recurring job is curating the universe.

## How it fits together

```text
headless machine
┌───────────────────────────────────────────────────────┐
│  IB Gateway  (headless, Dockerized)                   │
│    kept logged in by ibg-controller                   │
│    (credentials + TOTP 2FA, weekly re-auth)           │
│         │  TWS API socket  127.0.0.1:4001             │
│         ▼                                             │
│  fire  (Rust, native binary)                          │
│    broker sync · AI research pipelines · contrarian   │
│    ideal portfolio · planner · executor               │
│    Axum + Alpine.js web UI   127.0.0.1:8090           │
│    fire-mcp: MCP server + CLI door for agent sessions │
│    SQLite  ~/.fire/fire.sqlite                        │
└───────────────────────────────────────────────────────┘
```

The auth layer is **Dockerized** (ibg-controller + IB Gateway); `fire` itself
stays a **native** binary. You log in once; the system then maintains the
session indefinitely.

## What runs unattended

`fire` is a heartbeat of scheduled jobs over one SQLite database:

| Job | Cadence | What it does |
| --- | --- | --- |
| broker sync | 5 min (configurable) | positions + account values into the database |
| securities sync | 30 min | universe details from IBKR |
| fx sync | hourly | FX rates to EUR |
| history sync | 6 h (configurable) | daily bars feeding the contrarian signal |
| price pipeline | 30 min | agent sessions fetch current prices |
| pipeline manager | 60 s tick | runs due AI pipelines (conviction, opportunity, timing) |
| planner | configurable | rebalance plan from conviction + timing scores |
| executor | 30 min window (configurable) | executes the plan's next trade, sells before buys |

Trading is gated by the **research/live switch** (`trading_mode`), which
defaults to *research* and is enforced at the broker seam: in research no order
is sent — the executor logs the refusal and the plan is kept for the next
window. The gateway side carries its own `read_only_api` switch as a second
belt.

## Repository layout

| Path | What it is |
| --- | --- |
| `src/` | Rust core — broker seam, data sync, pipelines, strategy, planner, executor, web UI, MCP server |
| `src/bin/fire_mcp.rs` | the `fire-mcp` binary: MCP server + the CLI door agent sessions use to save judgments |
| `web/` | the single-page UI (Alpine.js, no build step), embedded into the binary at compile time |
| `pipelines/` | script pipelines (`price.py`) |
| `deploy/ib-gateway/` | Dockerized IB Gateway + ibg-controller auth stack |
| `scripts/` | Tooling: `fetch_ibkr_docs.py` (IBKR docs mirror), `ga_decode.py` (TOTP-secret extractor) |
| `docs/design/` | Design documents (authentication, config & secrets, order routing, planner timing, executor window, manual intent, removing securities, history fallback) |
| `docs/IBKR/` | Mirrored IBKR TWS API documentation (474 pages) |
| `docs/SETUP.md` | **How to set this up on a target device** |
| `docs/PIPELINES.md` | The research pipeline system |
| `docs/WEB-UI.md` | The web UI and its JSON API |
| `docs/MCP-SERVER.md` | The `fire-mcp` MCP server and CLI |

## Documentation

- **[docs/SETUP.md](docs/SETUP.md)** — step-by-step target-device setup: extract
  the TOTP secret, deploy the gateway, verify login, prove permanence.
- **[docs/PIPELINES.md](docs/PIPELINES.md)** — how the AI research pipelines work
  and how to manage them.
- **[docs/WEB-UI.md](docs/WEB-UI.md)** — the control plane: cards, settings, JSON API.
- **[docs/MCP-SERVER.md](docs/MCP-SERVER.md)** — `fire-mcp`: tools, CLI, how agents save judgments.
- **[docs/design/manual-intent.md](docs/design/manual-intent.md)** — the per-security buy/sell nudge: what one click changes, how it decays, and its guardrails.
- **[docs/design/removing-securities.md](docs/design/removing-securities.md)** — removing a name from the universe: flat vs held, the full-position exit, and what survives deletion.
- **[docs/design/history-fallback.md](docs/design/history-fallback.md)** — how daily bars are fetched robustly: a conid-first candidate ladder that never leaves the currency of the listing the app holds.
- **[docs/design/authentication.md](docs/design/authentication.md)** — why auth is
  hard and the design that solves it.

## Honest caveats

- **Unofficial broker automation.** The auth stack uses
  [ibg-controller](https://github.com/code-hustler-ft3d/ibg-controller), which is
  not affiliated with or endorsed by Interactive Brokers. It drives Gateway's GUI
  through a Java agent — powerful, but brittle to Gateway UI changes. Use at your
  own risk.
- **Live money.** This is built and verified against a real account, and the
  executor does place real orders once `trading_mode` is switched from its
  research default to live. Keep `research` until you mean it; the gateway's
  `read_only_api` is the second lock.
- **Both factors on one host.** Unattended TOTP means your IBKR password *and*
  your TOTP secret live on the same machine (in `~/.fire/fire.sqlite`); a host
  compromise yields both. Run it on a device only you control. See
  [docs/design/authentication.md](docs/design/authentication.md) §7.
