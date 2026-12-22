# fire — Target-Device Setup

How to deploy `fire` on a headless Linux machine so it manages an IBKR account
**unattended and permanently**: it logs itself in and re-authenticates every week
with no human involvement.

Read this alongside [`design/authentication.md`](design/authentication.md) (why
auth is hard and how the solution works).

## 0. What you are standing up

```text
headless Linux device
┌───────────────────────────────────────────────┐
│  IB Gateway  (headless, Dockerized)           │
│    kept logged in by ibg-controller           │
│    (credentials + TOTP 2FA, weekly re-auth)   │
│         │  TWS API socket  127.0.0.1:4001     │
│         ▼                                     │
│  fire  (Rust, native binary)                  │
│    sync · AI pipelines · planner · executor   │
│    web UI  127.0.0.1:8090 · fire-mcp door     │
└───────────────────────────────────────────────┘
```

Two layers:

1. **IB Gateway auth stack** (Docker) — headless IB Gateway + ibg-controller.
   Logs in with credentials + TOTP and keeps the session alive. **Done & proven.**
2. **fire** (Rust) — the whole app: broker sync, AI research pipelines, the
   contrarian signal, ideal portfolio, planner, executor, web UI, MCP server.
   **Built** (2026-12-22); trading is gated behind the
   research/live switch, which defaults to research.

This guide covers standing both up and verifying them. What fire does day to
day: the subsystem docs ([`PIPELINES.md`](PIPELINES.md),
[`WEB-UI.md`](WEB-UI.md), [`MCP-SERVER.md`](MCP-SERVER.md)).

## 1. Prerequisites

### Target device

- Headless **Linux** (x86_64 or arm64).
- **Docker** + **Docker Compose** (for the gateway stack).
- **Rust toolchain** to build `fire`:
  `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`
- Outbound network access to IBKR's servers.
- An **NTP-synced clock** — `timedatectl` must show
  `System clock synchronized: yes`. **TOTP breaks if the clock drifts.**

### IBKR account

- A live IBKR account with **Google Authenticator** (or another TOTP app) as the
  2FA method.
- Your IBKR **username** and **password**.
- Your **regional server** (found in step 3.4).

## 2. One-time: extract the TOTP secret

**Why.** IBKR forces a full 2FA re-authentication every week. To do that
unattended, ibg-controller must *compute* the TOTP code itself — which needs your
account's **base32 secret**, not a 6-digit code.

**The catch.** IBKR generates that secret when you first enrol and **never shows
it again** — you cannot retrieve it from IBKR's screens. But if you use **Google
Authenticator** (synced to your Google account), the app holds the secret and can
**export** it. That export is the only path.

**Steps:**

1. On your phone, open **Google Authenticator** → **⋮** (three-dot menu) →
   **Settings** → **Export accounts**. *(Older versions: "Transfer accounts".)*
2. Authenticate (device PIN / Google password).
3. Pick the **IBKR** entry. Google Authenticator shows a **single QR code** for it.
4. **Get that QR onto the target device** — any of:
   - screenshot it and copy the image over;
   - scan it with a QR-reader app and copy the `otpauth-migration://…` text;
   - share/export it as text if your GA version offers that.
5. Decode it with the bundled tool:

   ```bash
   # one-time dependency, for reading a QR *image*
   python3 -m pip install --user opencv-python-headless

   # from a screenshot of the QR:
   python3 scripts/ga_decode.py /path/to/qr.png

   # …or from the raw otpauth-migration:// URI:
   python3 scripts/ga_decode.py 'otpauth-migration://offline?data=...'
   ```

   You should see something like:

   ```text
   interactivebrokers.com   IBKR   TOTP  SHA1    d=6 p=30  secret=XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX
   ```

   The `secret=` value — **32 characters, base32** — is your `TWOFACTOR_CODE`.
6. **Sanity-check it** (optional). The secret should be 32 base32 chars
   (`A`–`Z`, `2`–`7`) and decode to 20 bytes:

   ```bash
   python3 -c "import base64;s='YOUR_SECRET';print(len(base64.b32decode(s)))"
   ```

   The definitive check is the login itself (step 4): a wrong secret fails at 2FA.
7. **Delete the QR screenshot / exported URI** once you have the secret. From here
   on it lives only in fire's settings (and in the gateway env file fire
   generates from them).

> **IB Key caveat.** If **IB Key** is also enabled, IBKR may send a *push*
> instead of asking for a TOTP code — and a push needs a human to tap it, which
> breaks unattended login. Ensure your **single** 2FA method for login is the
> authenticator (TOTP). If IBKR prompts "Enter Mobile Authenticator app code"
> (as it should), you are fine. If it tries to push an IB Key notification, disable
> IB Key in IBKR's security settings.

## 3. Deploy the auth stack

### 3.1 Get the code

```bash
git clone https://github.com/aristath/fire.git
cd fire/deploy/ib-gateway
```

### 3.2 Put the credentials where fire keeps them

Credentials live in fire's settings table (`~/.fire/fire.sqlite`), not in a
hand-edited file. Two ways in:

- **Through the app:** run fire once, open the UI at `http://127.0.0.1:8090`,
  fill the Settings card
  (IBKR user, password, TOTP secret, servers), save. Fire writes
  `deploy/ib-gateway/.env` from the database and recreates the gateway.
- **Or seed it the old way — only before the first fire run:**
  `cp .env.example .env && chmod 600 .env`, edit it, then run fire once: it
  imports the values into the settings table and regenerates the file from
  the database. The import marker is set on that first run, so a file seeded
  afterwards is ignored: the one-shot import never runs again, and the
  startup rewrite protects any secret the file holds that the database does
  not. The hand-edited file is then vestigial.

The fields the gateway stack reads:

```ini
TRADING_MODE=live                 # or 'paper' if you have a paper sandbox (note below)
TWS_USERID=your-ibkr-username
TWS_PASSWORD=your-ibkr-password
TWOFACTOR_CODE=the-32-char-secret-from-step-2
TWS_SERVER=your-regional-server   # see 3.4
READ_ONLY_API=yes                 # start 'yes' to verify safely; flip to 'no' to let fire trade
TWS_MASTER_CLIENT_ID=100
```

> **Paper vs. live.** A paper sandbox validates the *exact same* auth machinery
> without touching real money — **but paper trading is not enabled by default**;
> you must create a paper login first (Client Portal → Settings → Account
> Settings → Paper Trading Account). No paper sandbox? Use `TRADING_MODE=live`
> with `READ_ONLY_API=yes` for a safe first test (login works, orders cannot be
> placed). Set `READ_ONLY_API=no` only when you are ready for autonomous trading.

### 3.3 Ports

`docker-compose.yml` binds (localhost only):

| Purpose | Host | Container |
| --- | --- | --- |
| Live API (for `fire`) | `4001` | `4003` |
| Health endpoint | `8081` | `8080` |
| Paper API *(commented out by default)* | `4002` | `4004` |

If a host port is taken on your device, edit the **left** (host) side of the
mapping. The health port is `8081` in the committed file because `8080` was taken
on the reference machine.

### 3.4 Find your regional server

IBKR routes accounts to regional data centers; the Gateway must connect to the
right one. Common values include `cdc1.ibllc.com`, `cdc2.ibllc.com`, `ndc1.ibllc.com`
(the full list is in ibg-controller's `docs/BOOTSTRAP.md`).

**How to find yours:** point the Gateway at a candidate and read the error. A wrong
server returns *"this user is not authorized on this server"*; the right one logs
in. (The reference account resolved to `cdc1.ibllc.com` this way. Paper and live
can live on different servers — ibg-controller uses `TWS_SERVER_PAPER` for paper.)

### 3.5 Run it

```bash
docker compose pull
docker compose up -d
docker compose logs -f ib-gateway     # watch the login unfold
```

The state machine progresses:
`LAUNCHING → AGENT_WAIT → APP_DISCOVERY → LOGIN → POST_LOGIN → TWO_FA → DISCLAIMERS → API_WAIT → READY → MONITORING`

Key lines to look for:

- `Log In clicked successfully` — credentials accepted.
- `2FA handled successfully` — TOTP computed and submitted.
- `Controller ready (live) after Ns` — **you are in.**

## 4. Verify the login

### 4.1 Health endpoint

```bash
curl -s localhost:8081/health | python3 -m json.tool
```

Look for `"status": "healthy"`, `"state": "MONITORING"`, `"api_port_open": true`,
`"jvm_alive": true`.

### 4.2 Start fire and watch it work

```bash
cd ../..                                   # repo root
cargo build --release
./target/release/fire
```

On first start fire creates `~/.fire/` (the database and the work directory),
imports any values seeded the old way into the settings table once, writes the
gateway env file from the database, and starts the heartbeat: broker sync,
securities/fx/history sync, the price pipeline, the pipeline manager, planner,
executor — plus the web UI. The heartbeat line on stdout lists every registered
job.

Open **<http://127.0.0.1:8090>** (the `web_addr` setting; localhost by default).
The securities table filling up from the broker, the plan card, and pipeline
runs are your proof that auth works and the API can see your account.

> Broker connections use fixed client-id pools — 110–119 (web), 120 (fire-mcp
> live prices), 122 (broker sync), 133 (history), 134 (executor); the
> gateway/controller uses `100` (`TWS_MASTER_CLIENT_ID`). There is no
> client-id setting to get wrong; configuration comes from the settings table.

## 5. Prove permanence (the whole point)

IBKR forces a full re-authentication **weekly** (reset around 01:00 ET Sunday).
The real test of "set once, forget forever":

1. Leave the stack running across a **Sunday → Monday** boundary.
2. ibg-controller should **re-auth automatically** (it computes the TOTP code from
   the stored secret — no human).
3. Confirm it stayed up:

   ```bash
   curl -s localhost:8081/health | python3 -m json.tool    # still healthy
   docker compose logs ib-gateway | grep -iE 're-auth|2FA|auth_success'
   ```

   The `/health` field `last_auth_success_ts` should advance past the weekly
   boundary.

If it survives a Sunday untouched, the system is genuinely unattended. **After
that you never log in again** — unless one of the rare events in
[design doc §5](design/authentication.md) occurs (e.g. re-enrolling the
authenticator, which issues a new secret and needs one re-entry).

## 6. Security notes

- **The database holds your password + TOTP secret**, in plain text, and the
  settings UI shows them unmasked — by explicit choice: this app is
  local-only. Keep `~/.fire/fire.sqlite` at `chmod 600` on a machine only you
  control; the generated gateway `.env` beside it is gitignored the same way.
- **Ports bind to `127.0.0.1` only** — the Gateway API and health endpoint are not
  exposed to the network.
- **Both factors on one host** — a host compromise yields both your password and
  your TOTP secret. This is inherent to unattended TOTP automation (the
  alternative, IB Key push, requires a human at every login). Full-disk encryption
  is recommended for a physical box.
- **The secret is static.** The TOTP base32 secret does not rotate on its own. It
  changes only if you re-enroll the authenticator.

## 7. Troubleshooting

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| `Unrecognized Username or Password` | Wrong credentials | Re-check `TWS_USERID` / `TWS_PASSWORD` |
| Stuck at `TWO_FA`, "No 2FA dialog appeared" | IBKR sent an IB Key *push*, not a TOTP prompt | Make TOTP the single 2FA method (disable IB Key) |
| `this user is not authorized on this server` | Wrong regional server | Try another `TWS_SERVER` (see 3.4) |
| "Paper Account Notice" / no paper access | Paper sandbox not created | Create a paper login, or use `TRADING_MODE=live` + `READ_ONLY_API=yes` |
| `api_port_open: false` after login | Gateway still starting, or a post-login modal is blocking | Wait; check logs for "Unrecognized modal" |
| TOTP codes rejected | Clock drift | Sync the clock (NTP / `timedatectl`) |
| Health on the wrong port | `8081` taken | Change the host side of the health mapping in `docker-compose.yml` |

For deeper debugging, set **Controller debug** in the Settings card (or
`CONTROLLER_DEBUG=1` in the gateway `.env` by hand) and restart the stack;
ibg-controller then logs full Gateway window dumps.

## 8. Operating it

The app itself is built — strategy, planner, SQLite, web UI, MCP server; the
subsystem docs ([`PIPELINES.md`](PIPELINES.md), [`WEB-UI.md`](WEB-UI.md),
[`MCP-SERVER.md`](MCP-SERVER.md)) describe how each part works. Run fire, back
up `~/.fire/fire.sqlite` (it is the only copy of every credential and
holding), and curate the universe.
