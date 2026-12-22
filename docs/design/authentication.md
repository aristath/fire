# fire — Authentication Layer Design

**Status:** design **proven against a live account** (2026-12-12) · **Target:** headless Linux device, **live** IBKR account. The gateway stack is **Dockerized** (ibg-controller); `fire` itself stays native.

## 1. The requirement

- The app runs on a **headless Linux device** against the user's **live** IBKR account.
- The **web UI** (Alpine.js on Axum) is where the user **logs into IBKR once**.
- The system then **keeps that session permanent and unattended**: no weekly manual logins, survives restarts, "set once, forget forever."
- UI appearance is irrelevant; function is not.

## 2. Hard constraints (why this is hard)

From IBKR's own docs and FAQ:

- The **TWS API cannot authenticate itself.** It connects to an *already-logged-in* IB Gateway/TWS session.
- IBKR **does not support headless (GUI-less) Gateway/TWS login** — login is a GUI flow (credentials + 2FA).
- **2FA is mandatory**, and IBKR **forces a re-authentication weekly** (Sunday ~01:00 ET reset).
- **No token/OAuth shortcut for retail:** "OAuth 2.0 is **not available to Individual account structures**"; individuals "must make requests via the CP Gateway" — itself a manual-login Java app with *less* capability.

**Conclusion:** the only unattended, full-capability path is a **headless IB Gateway that logs itself in and re-authenticates automatically.** That is what this design provides. The "permanent session" is not a property of the Rust app — it's a property of an IB Gateway kept logged-in by an automation layer.

## 3. Architecture

> **Deployment note:** this section describes the *logical* architecture. The
> validated deployment runs the Gateway + ibg-controller as a **Docker** stack (see
> [`../deploy/ib-gateway/`](../../deploy/ib-gateway/)) for portability and
> permanence; `fire` stays a **native** binary. The systemd-native variant below
> remains an alternative; Docker is what is proven. Some UI responsibilities
> drawn below (session-health polling, command-server actions) remain design
> intent — see §6.

```text
  ┌─────────────────────────── headless Linux device ───────────────────────────┐
  │                                                                               │
  │   systemd: ibg-gateway.service                                               │
  │   ┌────────────────────────────────────────────────────────────────────┐    │
  │   │  Xvfb (virtual display) + matchbox-window-manager                    │    │
  │   │        │                                                             │    │
  │   │        ▼                                                             │    │
  │   │  IB Gateway JVM (IBKR 10.x)  ── -javaagent:gateway-input-agent.jar   │    │
  │   │        │            ▲  (agent does setText/doClick from INSIDE JVM)  │    │
  │   │        │ Unix socket │                                               │    │
  │   │        ▼            │                                               │    │
  │   │  gateway_controller.py (Python, stdlib-only state machine)           │    │
  │   │    login → 2FA(TOTP) → apply API config → ready → monitor            │    │
  │   │    • /health endpoint      • command server (RESTART/RECONNECT/…)    │    │
  │   │    • adopts Gateway's daily restart • computes weekly TOTP itself     │    │
  │   └────────────────────────────┬───────────────────────────────────────┘    │
  │                                │ TWS API socket (127.0.0.1:4001 live)        │
  │   systemd: fire.service          ▼                                           │
  │   ┌────────────────────────────────────────────────────────────────────┐    │
  │   │  fire (Rust)                                                         │    │
  │   │    • connects to Gateway socket (trading core — already built)       │    │
  │   │    • hosts Axum web server → serves Alpine UI + JSON API             │    │
  │   │    • queries ibg-controller /health + command server for session UI  │    │
  │   └────────────────────────────────────────────────────────────────────┘    │
  └───────────────────────────────────────────────────────────────────────────────┘
```

Three pieces, each a systemd service (or one unit with dependencies):

1. **IB Gateway** — IBKR's Java app, headless under **Xvfb** + **matchbox-window-manager**. Exposes the TWS API socket (4001 live).
2. **ibg-controller** — a Python state machine plus a small **Java agent** loaded into Gateway's JVM (`-javaagent:`). It types the credentials, computes and types the TOTP code, handles dialogs, applies API settings, keeps the session alive, **adopts Gateway's daily restart**, and **completes the weekly re-auth**. Exposes `/health` and a command server. *(The Java agent exists because Gateway's Swing fields reject synthetic X11/AT-SPI input — the agent does the UI work from inside the JVM. TOTP is computed with the Python stdlib; no external tools.)*
3. **fire** (Rust) — connects to the Gateway socket and hosts the whole app:
   broker sync, research pipelines, planner, executor, the **Axum** server that
   serves the Alpine UI + JSON API, and the `fire-mcp` door agent sessions save
   judgments through.

## 4. One-time login flow (the web UI)

The UI is **where you log in once** — but it does not authenticate to IBKR itself; it feeds the controller that does.

1. First run: no session. UI shows a setup form.
2. User supplies: IBKR **User ID**, **password**, **TOTP base32 secret** (exported from the user's authenticator app — see §8.1), regional **server** (`TWS_SERVER`), trading mode — in the Settings modal of fire's web UI.
3. The values land in the settings table (`~/.fire/fire.sqlite`, mode 600) — the one home for every secret; no `.env` file is a source of truth. The mechanism is documented in [`config-and-secrets.md`](config-and-secrets.md).
4. fire materialises `deploy/ib-gateway/.env` from the database and **recreates** the gateway container (compose bakes `env_file` at creation, so a plain restart would not do) → ibg-controller reads the file at container start → Gateway logs in (agent types creds + TOTP) → session established.
5. Verify with the gateway's own `/health` endpoint (`curl -s localhost:8081/health`) and with fire itself: the UI's securities table fills from the live broker feed the moment the session is up.
6. From here the session maintains itself. The user never logs in again.

## 5. How the session stays permanent (and the honest limits)

**The requirement is absolute: zero scheduled human intervention.** Here is the precise truth, because the distinction matters:

- **IBKR *forces* a full re-authentication every week.** This is a hard-and-fast IBKR policy ("at least one full 2FA authentication each week") that **no application can avoid** — it is not a flaw of this design.
- **But "re-authentication" ≠ "you logging in."** With the TOTP secret stored, ibg-controller *computes the 6-digit code and completes the weekly re-auth itself.* You do nothing. This is the standard, proven way to run IB Gateway unattended — ibg-controller, ibeam, and IBGA all automate TOTP exactly this way.
- **Daily:** Gateway's own auto-restart fires; the controller **adopts** the new JVM. The session carries across — no re-login, no 2FA.

So the system re-authenticates weekly *automatically and invisibly*, and runs indefinitely. **There is no scheduled human login — not weekly, not quarterly, never.** The VNC/attended fallback in §6 is a *safety net for unexpected automation failure*, not a routine; with a valid secret and a single 2FA method it should never fire.

**What could actually force a one-time re-entry** — all rare, unpredictable, *not* scheduled, and the biggest one is in the user's hands:

| Event | Consequence | Notes |
| --- | --- | --- |
| **Re-activating the Mobile Authenticator app** (new phone / re-enrol) | IBKR issues a **new** TOTP secret; the stored one dies → one-time re-entry via UI | **The single biggest real threat to permanence — and it's user-controlled.** Don't re-enrol casually; if you do, paste the new secret once |
| Changing / compromising the IBKR password | one-time re-entry | IBKR does **not** appear to force periodic expiry (changes are user-initiated) |
| IBKR changes its auth flow | breaks until ibg-controller updates | Rare; not user's doing |
| Device / host failure | everything stops | Infrastructure, not a login issue |

**The honest ceiling:** no system can promise "never, under any circumstance, forever," because IBKR controls the other end and the TOTP secret is only stable until the authenticator is re-activated. But within normal operation — enrol the authenticator once, don't re-activate it, don't change the password — **the app re-auths itself weekly and runs permanently with zero intervention.** The TOTP base32 secret is a static seed; it does not rotate on its own.

## 6. The web UI is a control plane, not the authenticator

> **Implementation status (2026-12-22):** one-time setup and secret re-entry
> are built (the Settings modal — see §4 and
> [`config-and-secrets.md`](config-and-secrets.md)). The rest of this table is
> design intent, not built: session health is checked with the gateway's own
> `/health` endpoint (`curl -s localhost:8081/health`), not polled by the UI;
> there is no ALERT-token parsing, no command-server actions, and no VNC
> fallback in fire today.

| UI responsibility | Mechanism |
| --- | --- |
| One-time setup | Form → settings table → materialised gateway env → container recreated |
| Session health | Poll ibg-controller `/health` (logged in? upstream connected? last-auth ts? API port open?) → green/red |
| Alerting | Parse `ALERT_*` log tokens (`ALERT_2FA_FAILED`, `ALERT_PASSWORD_EXPIRED`, `ALERT_UPSTREAM_DOWN`, …) |
| Actions | Command server: `RESTART`, `RECONNECTACCOUNT`, `ENABLEAPI` (auth-token protected) |
| Attended fallback | If automation can't finish 2FA, a **VNC** endpoint (or secret re-entry) to finish by hand — should be rare |

## 7. Secrets — what's stored, and the honest cost

Stored on the device in the settings table (`~/.fire/fire.sqlite`, mode 600) —
the one home for every secret since the config refactor (see
[`config-and-secrets.md`](config-and-secrets.md)):

- IBKR **password**
- IBKR **TOTP base32 secret** — the seed behind your Mobile Authenticator
- (User ID, server, mode are config, not secrets)

fire materialises `deploy/ib-gateway/.env` (mode 600, gitignored) from the
database so the gateway container can read its credentials at start; the file
is a generated copy, never a second source of truth. The UI shows the stored
values unmasked — by explicit choice, for a local-only app.

**The honest cost, stated plainly:** with TOTP automation, your password *and* your second factor live on the same host. **Whoever takes over the device has both factors.** This is inherent to "unattended, with no phone at login time." Mitigations: run on a device only you control; secrets in files readable only by the owner (the 600-mode database and the generated gateway env file — never in argv); strict permissions; full-disk encryption if it's a physical box. The alternative — IB Key push — keeps the second factor on your phone but **requires a human to approve every single login**, which defeats "set once, forget forever." You asked for permanent + unattended; TOTP-on-host is the trade that buys it.

## 8. Setup prerequisites (one-time user actions)

1. **Obtain the TOTP base32 secret from your authenticator app.** IBKR generates it at enrolment but never re-displays it, so you cannot retrieve it from IBKR's screens afterwards. If you use Google Authenticator (synced to your Google account), export it there — **⋮ → Settings → Export accounts → IBKR → QR** — then decode it with `scripts/ga_decode.py` (full steps in [`../SETUP.md`](../SETUP.md) §2).
2. **Run exactly one 2FA method.** If both IB Key and Mobile Authenticator are enabled, unattended login **fails** (Gateway pre-selects IB Key; switching mid-login gets the session kicked → "Re-login is required"). Remove IB Key (or any method you won't automate) so only Mobile Authenticator/TOTP remains.
3. Know your **regional server** (`TWS_SERVER`) for your IBKR account.

## 9. Failure modes & recovery

| Failure | Behaviour | Recovery |
| --- | --- | --- |
| CCP lockout (rate-limit after failed logins) | controller backs off 60s→600s, retries in-JVM | usually clears in 5–60 min; leave it |
| Stale / invalid TOTP secret | halts, `ALERT_2FA_FAILED` | re-enter secret in UI |
| Wrong / multiple 2FA methods | halts, `ALERT_2FA_FAILED` | fix in Client Portal (one method) |
| Password expired / changed | `ALERT_PASSWORD_EXPIRED` | re-enter password in UI |
| Upstream link lost | `UPSTREAM_DOWN` after 10 min; auto-relaunch (unattended) | controller recovers; watch `/health` |
| Gateway daily restart | adopted, no re-login | none |
| Weekly re-auth | TOTP computed automatically | none |

## 10. Tool choice

**ibg-controller** (code-hustler-ft3d) is the pick. It is purpose-built for unattended Gateway: computes TOTP from the base32 secret (weekly re-auth automatic), exposes `/health` + a command server (which the UI consumes), has stable `ALERT_*` tokens, adopts Gateway's daily restart, and ships both a Docker image (what we use) and a native `make install` path. **IBGA** (heshiming) is the fallback — same idea via a JVMTI agent.

## 11. Honest risks

- **Unofficial.** ibg-controller is not affiliated with or endorsed by IBKR — "use at your own risk." It drives Gateway's UI through a Java agent, which is brittle to Gateway UI changes (mitigated: it pins Gateway versions).
- **Security surface.** Password + TOTP secret on the host (§7).
- **Native adaptation.** ibg-controller is **Docker-first**. The native path (their supported `make install` + release tarball) requires assembling what Docker bundles — Xvfb, matchbox, and a VNC server for fallback — and using systemd restart policies instead of Docker's. Feasible, but more integration care than `docker run`.
- **Single point of fragility.** The entire unattended promise rests on TOTP automation working. If IBKR changes its auth flow, this breaks until ibg-controller updates.
