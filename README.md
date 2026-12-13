# fire

An autonomous FIRE / retirement investment manager for a single **Interactive
Brokers (IBKR)** account. You curate the universe of securities and deposit
monthly; the app researches, plans, and executes trades — **no human-in-the-loop
approval** — running unattended on a headless machine.

It is a ground-up **Rust** rewrite of a strategy proven over ~2 years in a
Python app called Sentinel, re-plumbed from TraderNet/Freedom24 to IBKR. The
functional spec of that proven system lives in [`docs/analysis/`](docs/analysis/).

> **Status — the hard part is proven; the app is not yet built.**
> The riskiest, most uncertain piece — *unattended, permanent IBKR
> authentication* — is **built and verified against a live account** (2026-12-12):
> a headless IB Gateway logs itself in (credentials + a self-computed TOTP second
> factor) and keeps the session alive through IBKR's forced weekly re-auth.
> The trading brain (strategy, planner), the SQLite database, and the web UI are
> **not yet built**. See [`docs/PROGRESS.md`](docs/PROGRESS.md).

## The strategy in one line

*Buy low, sell high* — on a hand-curated universe of decade-horizon names, where
AI research supplies long-term conviction (what to hold, and how much) and a
deterministic contrarian score supplies timing (when to act). The human's only
recurring job is curating the universe.

## How it fits together

```
headless machine
┌───────────────────────────────────────────────┐
│  IB Gateway  (headless, Dockerized)           │
│    kept logged in by ibg-controller           │
│    (credentials + TOTP 2FA, weekly re-auth)   │
│         │  TWS API socket  127.0.0.1:4001     │
│         ▼                                     │
│  fire  (Rust, native binary)                  │
│    broker core · strategy · planner · SQLite  │
│    Axum + Alpine.js web UI      (to be built) │
└───────────────────────────────────────────────┘
```

The auth layer is **Dockerized** (ibg-controller + IB Gateway); `fire` itself
stays a **native** binary. You log in once; the system then maintains the
session indefinitely.

## Repository layout

| Path | What it is |
|---|---|
| `src/` | Rust core — currently: connect to IB Gateway, read account + positions |
| `deploy/ib-gateway/` | Dockerized IB Gateway + ibg-controller auth stack |
| `scripts/` | Tooling: `fetch_ibkr_docs.py` (IBKR docs mirror), `ga_decode.py` (TOTP-secret extractor) |
| `docs/analysis/` | Functional analysis of Sentinel — the proven strategy being ported |
| `docs/design/` | Design documents (authentication) |
| `docs/IBKR/` | Mirrored IBKR TWS API documentation (474 pages) |
| `docs/SETUP.md` | **How to set this up on a target device** |
| `docs/PROGRESS.md` | What's done, what's proven, what's next |

## Documentation

- **[docs/SETUP.md](docs/SETUP.md)** — step-by-step target-device setup: extract
  the TOTP secret, deploy the gateway, verify login, prove permanence.
- **[docs/PROGRESS.md](docs/PROGRESS.md)** — the journey, what's verified, what's left.
- **[docs/design/authentication.md](docs/design/authentication.md)** — why auth is
  hard and the design that solves it.
- **[docs/analysis/](docs/analysis/)** — the proven strategy, documented from
  Sentinel's source.

## Honest caveats

- **Unofficial broker automation.** The auth stack uses
  [ibg-controller](https://github.com/code-hustler-ft3d/ibg-controller), which is
  not affiliated with or endorsed by Interactive Brokers. It drives Gateway's GUI
  through a Java agent — powerful, but brittle to Gateway UI changes. Use at your
  own risk.
- **Live money.** This is built and verified against a real account. The trading
  core is currently read-only, but the gateway is configured for live trading.
- **Both factors on one host.** Unattended TOTP means your IBKR password *and*
  your TOTP secret live on the same machine; a host compromise yields both. Run it
  on a device only you control. See
  [docs/design/authentication.md](docs/design/authentication.md) §7.