# fire — the MCP server (`fire-mcp`)

`fire-mcp` is fire's door: the single way in for **agents** to read fire's state
and save their judgments. It is a second binary built from the same crate
([`../src/bin/fire_mcp.rs`](../src/bin/fire_mcp.rs), logic in
[`../src/mcp.rs`](../src/mcp.rs)), and it has two faces:

1. **An MCP server** — stdio JSON-RPC (`fire-mcp serve`, the default), so any
   MCP-capable agent can mount fire's tools.
2. **A CLI** — one subcommand per tool, JSON argument in, JSON result out. This
   is the face pipeline prompts use: every seeded prompt ends by telling the
   agent to run a `fire-mcp` bash command with its verdict.

It talks to the database **directly** — fire the process does not need to be
running. The one exception is `live-prices`, which opens a TWS API connection
(client id **120**) and needs the IB Gateway up; it matches broker positions
to universe rows by conid, then falls back to delayed quotes for the rest.

## The tools

| Tool | What it does |
| --- | --- |
| `get_fire_securities` | fire's universe — every security fire knows (holdings plus watchlist) with identity fields and the stored price and its timestamp |
| `put_price` | store the current market price of a security (listing currency, never converted; refused for unknown conids, wrong currency, non-positive prices) |
| `set_security_switches` | per-security `allow_buy` / `allow_sell` trade switches |
| `set_security_venue` | route a security to another listing venue of the same ISIN (e.g. when the primary venue has no market-data subscription); null clears the override |
| `call_pipeline` | run a **script** pipeline on demand (e.g. `price`) without waiting — returns immediately with the log path; the run continues in the background |
| `save_opportunity_score` | store the opportunity judgment: score 0..1 + reasoning + the six-dimension breakdown (fair_value, peers, own_history, fundamental_momentum, tailwind, entry_timing) |
| `get_opportunities` | every stored opportunity judgment |
| `save_conviction` | store the 10-year verdict: score 0..1 (0.5 neutral) + rationale |
| `get_convictions` | every stored conviction |
| `save_timing` | store the timing judgment: score 0..1 on the five-band scale (strong sell → strong buy) + reasoning — the most perishable judgment fire keeps |
| `get_timings` | every stored timing judgment |
| `get_signals` | every deterministic contrarian signal: score + the full metric bundle (drawdown, RSI, momentum, volatility, volume surge, turn and freefall flags) — the audit trail |
| `get_positions` | every held position as last synced from the broker (a read of the stored picture, not a live broker call) |
| `save_judgment` | the uniform write door the pipeline prompts use: `kind` picks the columns — `conviction`, `opportunity`, `timing`, or `price` |

Every write is validated at the door: unknown conids, scores outside 0..1, and
empty reasoning are refused with a reason. The table above paraphrases the
tools' own descriptions — `tools()` in [`../src/mcp.rs`](../src/mcp.rs) is the
reference, schemas included.

## The CLI

Each tool has a kebab-case subcommand. The argument is JSON — as an argument,
or on stdin when the argument is `-` or omitted:

```bash
fire-mcp get-securities                          # the universe, as JSON
fire-mcp get-positions                           # stored broker picture
fire-mcp get-signals                             # contrarian bundles

echo '{"conid": 29612246, "currency": "EUR", "price": 42.70}' | fire-mcp put-price
echo '{"conid": 29612246, "kind": "timing", "score": 0.72, "reasoning": "..."}' | fire-mcp save-judgment

fire-mcp call-pipeline price '{"conids": [29612183]}'   # on-demand script run
fire-mcp live-prices                                    # broker-priced universe (needs the gateway)
```

`serve` (the default, with no subcommand) reads one JSON-RPC request per line
from stdin and writes one response per line: `initialize`, `tools/list`,
`tools/call`. Point any MCP client at the binary:

```json
{ "command": "/path/to/fire-mcp", "args": [] }
```

**Exit codes:** 0 success · 1 tool error (the reason is on stdout/stderr) ·
2 usage error (unknown command, unreadable stdin).

## Who uses it

- **The pipeline prompts** — via `{{save_cmd}}`, which the runner substitutes
  with this binary's absolute path; the agent runs
  `fire-mcp save-judgment '{...}'` in its session bash
  ([`PIPELINES.md`](PIPELINES.md)).
- **`price.py`** — `get-securities`, `live-prices`, and the agents it launches
  use `put-price` ([`../pipelines/price.py`](../pipelines/price.py)).
- **Any external agent or human** — the CLI is documented by the tool list
  above; fire the process need not be running for any of it except
  `live-prices`.

## Operational notes

- The database must exist: start `fire` once before first use (it refuses to
  guess — a missing `~/.fire/fire.sqlite` is an error, not an empty start).
- `fire-mcp` is rebuilt alongside `fire` (`cargo build` produces both); fire
  passes its own copy's path to jobs and prompts, so the two binaries are
  always built from the same code.
- Client id map, for the record: 100 gateway/controller · 110–119 web ·
  120 fire-mcp live prices · 122 broker sync · 133 history · 134 executor.
