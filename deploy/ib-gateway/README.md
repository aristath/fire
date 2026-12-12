# IB Gateway auth stack (ibg-controller)

The authentication layer for `fire`: a headless **IB Gateway** that logs itself
in and stays logged in **permanently, unattended** — including the weekly
re-authentication IBKR forces. `fire` connects to it like any TWS API client;
this stack places no orders on its own.

It uses [ibg-controller](https://github.com/code-hustler-ft3d/ibg-controller)
(a Python state machine + a Java agent inside Gateway's JVM) to automate the
GUI login and compute the TOTP second factor from your stored secret.

> **Unofficial.** Not affiliated with or endorsed by Interactive Brokers.
> Use at your own risk. See `docs/design/authentication.md` (repo root) for
> the full rationale.

## Why this exists

IBKR does not support headless (GUI-less) login, forces a full 2FA re-auth
every week, and offers no token/OAuth path for retail accounts. So a permanent
unattended session means an IB Gateway kept logged-in by an automation layer.
This directory stands that layer up.

## Prerequisites (one-time, in IBKR Client Portal)

1. **Enrol in Mobile Authenticator** (Settings → Security → Secure Login
   System → Mobile Authenticator). It gives you a **base32 secret**.
2. **Run exactly ONE 2FA method.** Remove **IB Key** (and anything else you
   won't automate). With two methods enabled, unattended login FAILS.
3. Keep the base32 secret handy — you'll paste it into `.env`.
4. Find your **regional server** (ibg-controller `docs/BOOTSTRAP.md`).

## Setup

```bash
cp .env.example .env       # fill in credentials + TOTP secret
docker compose pull
docker compose up -d
```

`.env` is gitignored — it holds secrets. Never commit it.

## Verify

```bash
curl -s localhost:8080/health    # 200 = logged in & serving; 503 = not ready
docker compose logs -f ib-gateway
```

`fire` connects to the API at `127.0.0.1:4002` (paper) / `127.0.0.1:4001` (live).

## Prove it (the whole point)

1. Start in **paper** mode — it validates the *exact same* auth machinery
   (login + TOTP + weekly re-auth) without touching live money.
2. Confirm `/health` goes green and stays green.
3. **Sit through a Sunday** (~01:00 ET reset): ibg-controller should re-auth
   automatically via TOTP with no human. That observation *is* the proof.

## Switch to live

Set `TRADING_MODE=live`, your live `TWS_SERVER`, and swap the port mapping in
`docker-compose.yml` (4001:4003). Only after the paper proof.

## Security

- `.env` holds your password + TOTP secret; it is gitignored and ports bind to
  `127.0.0.1` only.
- Inherent trade-off: password + TOTP secret live on this host, so a host
  compromise yields both factors. Run on a machine only you control.