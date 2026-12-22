# fire — Pipelines

How fire's research gets done. A **pipeline** turns the universe into stored
judgments. There are two kinds:

- **Agent pipelines** — a prompt template in the database; each run walks the
  stale securities and launches one agent session per security. The seeds are
  conviction, opportunity, and timing.
- **Script pipelines** — plain Python code in the pipelines directory. The one
  that exists today is `price.py`.

Both kinds save their results through the same door: **`fire-mcp`** (see
[`MCP-SERVER.md`](MCP-SERVER.md)). The judgment columns are written only
through that door — the one derived exception is `conviction_ideal_weight`,
which the ideal portfolio computes from the stored conviction scores.

## What pipelines produce

| Pipeline | It judges | Lands in | Consumed by |
| --- | --- | --- | --- |
| conviction | 10-year quality — is this a good company to own for a decade? | `securities.conviction_*` | the ideal portfolio (goal weights) and the planner's conviction gate |
| opportunity | is it cheap **now** — six scored dimensions weighed into one score | `securities.opportunity_*` | the timing prompt as input; the planner no longer reads it directly |
| timing | is **this moment** favorable — buy / hold / sell on five bands | `securities.timing_*` | the planner's single source for "when" (sleeves, buy ordering, sell ranking) |
| price | the current market price, in the listing currency | `securities.price_*` | the securities view and the planner's price fallback |

The judgment columns live in the wide `securities` table
([`../src/securities.rs`](../src/securities.rs)); every run of every pipeline
updates columns there, never a separate table.

## Agent pipelines

### The definition

Each agent pipeline is a row in the `pipelines` table
([`../src/pipelines/storage.rs`](../src/pipelines/storage.rs)):

| Field | Meaning |
| --- | --- |
| `id` | the pipeline's name (`conviction`, `opportunity`, `timing`, …) |
| `enabled` | 1 = the manager considers it |
| `prompt_template` | the prompt, with `{{column}}` substitutions |
| `freshness_column` | which securities column's timestamp decides staleness |
| `freshness_secs` | how old that timestamp may get before the security is stale |
| `timeout_secs` | per-session timeout |
| `interval_secs` | how often the manager may re-run the pipeline |
| `expose_columns` | the columns whose real values the prompt may see |
| `workdir_suffix` | extra workdir segment under the security's workspace |
| `last_run_at` | when the manager last ran it (set after every run) |

### The run cycle

The `pipeline_manager` job ticks every 60 seconds
([`../src/pipelines/mod.rs`](../src/pipelines/mod.rs)). Each tick:

1. Loads the enabled definitions whose `last_run_at` is null or older than
   `interval_secs`.
2. For each due definition, runs it; then stamps `last_run_at`.

A run ([`../src/pipelines/runner.rs`](../src/pipelines/runner.rs)):

1. Loads the whole universe from `securities`, ordered by symbol.
2. Keeps only the **stale** securities: the freshness column's timestamp is
   missing, unparseable, or older than `freshness_secs`. Staleness is the only
   retry state — whatever failed gets picked up by the next run automatically.
3. Builds one prompt per stale security (substitution rules below).
4. Launches the agent sessions **sequentially**, with a 60-second pause between
   them, each in the security's workspace
   `~/.fire/work/securities/<conid>[/<workdir_suffix>]/`, each bounded by
   `timeout_secs`. The command is `agent_bin --print --tools <tools> <prompt>`;
   the tools list comes from `FIRE_SESSION_TOOLS` (default `bash,read`) and the
   agent binary from the `agent_bin` setting (default `pi`).

One session runs at a time; the currently running security is exposed at
`GET /api/pipelines/running` so the UI stats card can show it.

### Prompt substitution

The template may reference any of the 43 known securities columns as
`{{column}}` (the full list is `VALID_COLUMNS` in
[`../src/pipelines/types.rs`](../src/pipelines/types.rs) — identity, switches,
judgments, position state, prices). Rules:

- a column **not** listed in `expose_columns` renders as `(not exposed)` —
  `expose_columns` decides which columns the agent sees;
- `{{save_cmd}}` is replaced with the path of the `fire-mcp` binary — the only
  way the prompt knows how to save;
- everything else in the template passes through untouched.

### The save contract

The prompt ends by telling the agent to save its judgment by running a bash
command of this shape (this is exactly what the seeded prompts do):

```text
fire-mcp save-judgment '{"conid": 29612246, "kind": "timing", "score": 0.72, "reasoning": "..."}'
```

`kind` is `conviction`, `opportunity`, `timing`, or `price`; opportunity carries
a `details` object with the six dimension breakdowns. The door validates
everything (unknown conid refused, scores outside 0..1 refused, empty reasoning
refused) and writes the matching `securities` columns.

### The seeded defaults

`seed_defaults` inserts these three on first start (they are editable; seeds
never overwrite an existing row):

| id | freshness | interval | timeout | sees beyond identity | workdir |
| --- | --- | --- | --- | --- | --- |
| conviction | `conviction_updated_at`, 7 days | 6 h | 1 h | — | — |
| opportunity | `opportunity_fetched_at`, 72 h | 6 h | 1 h | — | — |
| timing | `timing_as_of`, 24 h | 6 h | 1 h | conviction + opportunity + contrarian + position + previous timing | `timing/` |

### Editing and running them

- **The UI** has a pipeline-manager card: enable/disable, edit the prompt
  template, the freshness column (a dropdown of valid columns) and its age,
  the interval and timeout (number + unit fields), and the exposed columns.
  Saving goes through `PUT /api/pipelines/{id}` (every field optional, column
  names validated at the door).
- **"Run now"** (`POST /api/pipelines/{id}/run`) does not run anything
  synchronously — it clears `last_run_at`, so the manager picks the pipeline up
  on its next tick (within 60 seconds).
- **New pipeline ids** are not created through the API (the update endpoint
  404s on unknown ids): add the row directly in the database, or seed it in
  code. The UI manages what exists.

## Script pipelines

A script pipeline is a Python file in the pipelines directory (the
`pipelines_dir` setting, default `<repo>/pipelines`). The contract:

- **Environment:** `FIRE_WORK` (work root), `FIRE_MCP` (the fire-mcp binary),
  `FIRE_AGENT` (the agent binary) — fire injects all three;
- **Arguments:** optional JSON on stdin, e.g. `{"conids": [29612183]}`;
- **Exit code:** 0 means success; a non-zero exit is logged as a failed run.

### price.py — the price pipeline

[`../pipelines/price.py`](../pipelines/price.py) keeps fire's record of current
prices fresh:

1. Reads the universe with `fire-mcp get-securities`.
2. Keeps the securities whose stored price is older than 24 hours, or that have
   no stored price at all.
3. Asks `fire-mcp live-prices` which conids the broker can price live right
   now, and **skips those**. If the check itself fails, nothing is skipped (it
   does not guess either way).
4. Applies the optional `{"conids": [...]}` filter.
5. For each remaining stale security: launches one agent session (`pi
   --print --tools bash,read` by default; 60 s pause between sessions,
   30-minute per-session timeout) in the security's workspace. The prompt
   carries the security's full definition as JSON and tells the agent to find
   the price in its listing currency, write `price.json`, and save it with
   `fire-mcp put-price < price.json`.

Every failure is logged to stderr and the run continues — one bad security
never stops the walk. Whatever did not land is stale again by the next trigger,
and the next trigger retries it.

### Scheduling and on-demand runs

- The scheduler runs `price.py` every 30 minutes as a script job (6 h timeout).
- On demand, through the MCP door: `fire-mcp call-pipeline price
  '{"conids": [123]}'` spawns the script immediately with the args on stdin and
  returns at once with the log path — `<work>/pipeline-runs/<id>-<ts>.log`.
  (`call_pipeline` runs **script** pipelines only; agent pipelines are managed
  through the UI/API above.)

## Failure semantics, once more, because it is the whole design

No pipeline can crash the runtime. A failed session is logged and skipped; a
failed run is logged and the definition's `last_run_at` still advances (the
manager moves on); stale data retries on the next trigger. The only state that
matters is **staleness** — fresh means done, stale means pending.
