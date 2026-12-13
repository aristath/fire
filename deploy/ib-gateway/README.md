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

1. **Get your TOTP base32 secret from your authenticator app.** IBKR generates
   it at enrolment but never re-displays it. With Google Authenticator (synced),
   export it: **⋮ → Settings → Export accounts → IBKR → QR**, then decode with
   `../../scripts/ga_decode.py`. Full steps: `../../docs/SETUP.md` §2.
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
curl -s localhost:8081/health    # 200 = logged in & serving; 503 = not ready
docker compose logs -f ib-gateway
```

`fire` connects to the API at `127.0.0.1:4002` (paper) / `127.0.0.1:4001` (live).

## Prove it (the whole point)

1. Confirm `/health` goes green (`state: MONITORING`, `api_port_open: true`)
   and stays green.
2. Point `fire` at it and check it reads your account + positions.
3. **Sit through a Sunday** (~01:00 ET reset): ibg-controller should re-auth
   automatically via TOTP with no human. That observation *is* the proof of
   permanence.

> **Paper vs. live.** A paper sandbox validates the *same* machinery without
> touching money — **but it is not enabled by default** (create one first:
> Client Portal → Settings → Account Settings → Paper Trading Account). The
> reference account had no paper sandbox, so it was verified **live**; `fire` is
> currently read-only (places no orders), and `READ_ONLY_API=yes` is available
> for a belt-and-braces first test. This `docker-compose.yml` is already wired
> for **live** (host `4001`); see `../../docs/SETUP.md` for the full walkthrough.

## Security

- `.env` holds your password + TOTP secret; it is gitignored and ports bind to
  `127.0.0.1` only.
- Inherent trade-off: password + TOTP secret live on this host, so a host
  compromise yields both factors. Run on a machine only you control.