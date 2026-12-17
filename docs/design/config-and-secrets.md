# Configuration and secrets: the refactor plan

Status: proposal — not implemented. Nothing here is built yet.

## The decisions this document implements

1. **One home for state: `~/.fire/`.** The database always lives at
   `~/.fire/fire.sqlite`, an absolute path. No relative default, no
   working-directory dependence, no `FIRE_DB` environment variable.
2. **Credentials, API keys and every configurable value live in the
   database**, in the existing `settings` table, and are read from there.
   No `.env` file holds anything.
3. **A settings UI exposes all of it.** Values render as plain
   `<input type="text">` fields — deliberately not password fields — so
   the user can see what is stored. This app is local-only and not
   exposed to the web; the user has explicitly waived confidentiality
   of these values at rest and in the UI.

## Current inventory (verified against the tree)

| What | Where it lives today | Who reads it | Notes |
| --- | --- | --- | --- |
| Database path | env `FIRE_DB` (unset) → code default `../fire.sqlite` | `src/main.rs` | **Relative to the working directory.** The running instance works only because it is launched from the repo root. Launch from anywhere else and fire opens a different, empty database. |
| IBKR gateway address | env `IB_GATEWAY_ADDR` (unset) → `127.0.0.1:4001` | `src/main.rs`, `src/mcp.rs` | |
| Web address | env `WEB_ADDR` (unset) → `127.0.0.1:8090` | `src/main.rs` | |
| Work directory | env `FIRE_WORK` (unset) → `$HOME/fire-work` | `src/main.rs`, `src/mcp.rs`, all four pipeline scripts | |
| Pipelines directory | env `FIRE_PIPELINES` (unset) → `<repo>/pipelines` | `src/main.rs`, `src/mcp.rs` | |
| Python binary | env `FIRE_PYTHON` (unset) → `python3` | `src/main.rs`, `src/mcp.rs` | |
| Agent binary | env `FIRE_AGENT` (unset) → `pi` | `src/main.rs`, `src/mcp.rs`, pipeline scripts | |
| `fire-mcp` path | derived from the executable's location, never env | `src/main.rs` | |
| IBKR user id, password, TOTP secret | `deploy/ib-gateway/.env` (mode 600, gitignored) | docker-compose `env_file: .env` → the ibg-controller container at container start | The `fire` binary never sees these; it trusts the already-authenticated localhost gateway socket. |
| `EODHD_API_TOKEN`, `FIRE_FLEX_TOKEN`, `FIRE_FLEX_QUERY_ID` | root `.env` (mode 600, gitignored) | **nobody** — zero readers in `src/`, `pipelines/`, `examples/` | Dormant. Flex history fetching was deferred; EODHD was never wired. |
| `trading_mode` and all user-stated numbers | DB `settings` table | throughout | Already database-stored; the model to follow. |
| Database file | `/home/aristath/fire.sqlite`, mode 644 | fire | World-readable; holds every holding. |

Two shapes of problem hide in that table:

- **Config** (paths, addresses, binaries): wrong defaults are silent
  footguns, as the relative DB path shows.
- **Secrets**: split across two `.env` files with two different owners
  (fire and the gateway container), and one pair of files with no reader
  at all.

## Target state

### Layout

```text
~/.fire/
  fire.sqlite          the one database, absolute path, always
  ib-gateway.env       generated: the gateway container's credentials
  work/                agent session artifacts, per-security workspaces
```

`~/.fire/` is created at startup if missing (directory, then database).
The DB path is a constant in code, not a setting and not an env var —
there is nothing to get wrong.

### Configuration keys (settings table, defaults in code)

Non-secret config, editable through the UI:

| Key | Default |
| --- | --- |
| `gateway_addr` | `127.0.0.1:4001` |
| `web_addr` | `127.0.0.1:8090` |
| `work_dir` | `~/.fire/work` |
| `pipelines_dir` | `<repo>/pipelines` |
| `python_bin` | `python3` |
| `agent_bin` | `pi` |

Secrets and credentials, stored as plain strings in the same table:

| Key | Today's home |
| --- | --- |
| `ibkr_userid` | `deploy/ib-gateway/.env` |
| `ibkr_password` | `deploy/ib-gateway/.env` |
| `totp_secret` | `deploy/ib-gateway/.env` (`TWOFACTOR_CODE`) |
| `eodhd_api_token` | root `.env` (dormant) |
| `flex_token` | root `.env` (dormant) |
| `flex_query_id` | root `.env` (dormant) |

`trading_mode` and the user-stated numbers stay where they are.

### Reading config

A new `src/config.rs` owns the keys above: defaults, getters over the
settings table, and `ensure_home()` which creates `~/.fire/`. `main.rs`
and `mcp.rs` stop calling `env::var` entirely; the scheduler keeps
injecting values into pipeline environments, but the values come from
the database instead of from the launch environment. Pipeline scripts
themselves do not change: they still read `FIRE_WORK` / `FIRE_MCP` /
`FIRE_AGENT` from the environment fire hands them.

### The settings UI

One section on the existing page, above or beside the FIRE card:

- one plain text input per key above, secrets included, values visible
  as they are stored;
- a save button per section or one for the whole sheet;
- `GET /api/config` and `PUT /api/config` on the existing Axum server,
  reading and writing the settings table; no password-style masking
  anywhere, by explicit decision.

### The gateway credential flow

The ibg-controller container reads its credentials from an env file at
container start. Fire cannot hand it values directly, so fire becomes
the source of truth and **materialises** the container's env file:

- on every save of `ibkr_userid`, `ibkr_password`, `totp_secret` (and at
  startup), fire writes `~/.fire/ib-gateway.env` from the database;
- `deploy/ib-gateway/docker-compose.yml` changes `env_file: .env` to
  `env_file: ~/.fire/ib-gateway.env` (absolute paths are legal there),
  so the repo keeps no credential file at all;
- a credential change requires the container to restart (it reads the
  file at start). Fire issues `docker compose restart` for the gateway
  stack after writing the file — the same recovery path the daily IBKR
  reset already uses — and the controller re-logs-in unattended.

Alternative considered and rejected: keeping `deploy/ib-gateway/.env` as
the storage and treating the database as a copy. Two sources of truth
for the password is exactly the class of accident this refactor exists
to remove.

## Migration, in order

1. Stop fire.
2. `mkdir -p ~/.fire && mv /home/aristath/fire.sqlite ~/.fire/fire.sqlite`
   and `chmod 600` it (recommended even though confidentiality is
   waived: the file holds every holding).
3. One-shot import at startup: for each secret key, if the settings
   table has no value and a legacy `.env` supplies one, copy it in. The
   import runs before the first read of any secret.
4. Write `~/.fire/ib-gateway.env` from the database; repoint
   `docker-compose.yml`; `docker compose up -d` to pick up the new
   env file.
5. Delete the root `.env` and `deploy/ib-gateway/.env` once the UI
   shows the imported values (the user verifies in the UI before the
   files go).
6. Update `docs/SETUP.md` and the README's configuration section.

## Files touched

| File | Change |
| --- | --- |
| `src/config.rs` | new: keys, defaults, getters, `ensure_home()` |
| `src/main.rs` | drop every `env::var`; read config; create `~/.fire`; pass config-derived values to jobs and pipeline environments |
| `src/mcp.rs` | same reads for the manual pipeline path |
| `src/settings.rs` | the new keys join the existing ones |
| `src/web.rs` | `/api/config` GET/PUT |
| `web/index.html` | settings section, plain text inputs |
| `deploy/ib-gateway/docker-compose.yml` | `env_file` → `~/.fire/ib-gateway.env` |
| `pipelines/*.py` | none — environment injection keeps their contract |
| `docs/SETUP.md`, `README.md` | configuration section rewritten |
| tests | config defaults and `ensure_home`; config endpoint; import-from-legacy-env |

## Edge cases and consequences

- **No bootstrap chicken-and-egg.** The database path is a constant, so
  the thing that stores the secrets needs no secret to find itself.
- **Relative-path footgun dies.** Launching from any directory opens
  the same database.
- **Credential edits cost a gateway restart, automatically.** Save →
  file written → container restarts → controller re-authenticates
  unattended (the TOTP secret makes this hands-off). No confirmation
  step: the user stated the restart is automatic.
- **No emergency override exists.** If the database is gone, fire does
  not start; recovery is restoring the database, not an env var. This
  makes the database backup the one operational duty the refactor
  creates.
- **The UI shows every secret in plain text.** That is the user's
  explicit choice for a local-only app; it is recorded here so nobody
  "fixes" it later by adding masking.
- **The dormant tokens become live-ready.** Once Flex fetching and any
  EODHD use are wired, they read the database like everything else;
  until then the keys sit stored but unread, which is honest.
- **What is removed:** `FIRE_DB`, `IB_GATEWAY_ADDR`, `WEB_ADDR`,
  `FIRE_WORK`, `FIRE_PIPELINES`, `FIRE_PYTHON`, `FIRE_AGENT` as launch
  variables; both `.env` files. `FIRE_MCP` stays as fire's own derivation
  (exe-relative), not a user setting.

## Decisions (answered 2026-12-17)

1. **The work directory moves too:** its default is `~/.fire/work`.
   It stays a settings key so the UI can point it elsewhere if ever
   needed; the default is the home.
2. **No environment overrides at all.** Not even for emergencies. The
   consequence is stated plainly: a corrupt or missing database is a
   hard stop, and the database is now the only copy of every credential
   — back it up like the money it guards.
3. **The gateway restart is automatic** on every credential save: write
   `~/.fire/ib-gateway.env`, restart the container, controller
   re-authenticates unattended. No button, no confirmation step.