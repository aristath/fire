# The AI research pipeline — the slow brain

How Sentinel produces the long-term conviction rating that decides *what* to hold and *how much* of it. This is the most intricate subsystem: an **editable, folder-based task runtime** running multi-step, source-backed LLM research, scheduled by **freshness** rather than fixed cron, writing ratings back into the database.

Sources: `sentinel/task_definitions/` (the 9 folder tasks), `sentinel/tasks/definitions.py` + `tasks/runtime.py` (runtime), `sentinel/ai/` (LLM, memory, universe), `sentinel/database/memory_embeddings.py`.

---

## 1. What it produces

Per security, an **`ai_research_multiplier` in 0..1** stored in `securities`:

- `NULL` — never rated (never qualifies for a target weight; protected from loss-selling)
- `0.5` — neutral
- `> 0.5` — prefer (higher = stronger overweight)
- `< 0.5` / `0` — avoid / downgrade

The analysis behind each rating is **forward-looking and geopolitical** — announcements, politics, policy, supply-chain shifts, and their **decade-horizon** implications for a specific name. It is explicitly **not** fundamental analysis. A weekly comparative pass also ranks the universe **relative to itself (A > B > C)**.

This rating is the *only* input to ideal-portfolio weights (see [strategy-contrarian.md](strategy-contrarian.md) for the separate timing signal).

---

## 2. The nine folder tasks

Each task is a **directory** under `sentinel/task_definitions/` (bundled) overlaid into `$SENTINEL_HOME/tasks`. A task mixes `.py` steps, `.md` prompt templates, `.js`/`.mjs` orchestration, and a `task.json` manifest.

| Task | Enabled | Role |
|---|---|---|
| `refresh-securities-universe` | ✓ | Fetch the active universe from Sentinel; write a universe snapshot artifact |
| `schedule-next-security-analysis` | ✓ | Queue `analyze-security` for every security whose summary is missing/empty/**≥ 7 days old** |
| `analyze-security` | (queued) | **The heavy research task** — profile → bounded source-backed investigation → distill → report → persist to mem0 |
| `rate-security` | (queued) | Compose ~6 months of per-security research memory → produce the 0..1 rating → POST it |
| `schedule-rate-portfolio` | ✓ | Hourly freshness check; queue stale securities; queue `rate-portfolio` only when all summaries are fresh |
| `rate-portfolio` | ✓ | Rate the whole eligible universe **relative to itself**; POST every rating |
| `analyze-macro-bucket` / `refresh-macro-buckets` / `schedule-next-macro-analysis` | — | A parallel **macro-bucket** track (macro-level analysis buckets); same machinery, coarser unit |

Two facts shape the design:
- `analyze-security` and `rate-security` are `enabled: false` in their manifests — they are **never scheduled directly**. They are **queued** by the scheduler tasks and carry the `REQUIRES-INPUT` tag (they need to be told *which* security).
- Every task runs with `cwd = @/tasks/artifacts/{{task-id}}` and a **12-hour timeout** — these are long, multi-step research runs, not quick jobs.

---

## 3. Scheduling — freshness, not cron

This is the key departure from the fixed-job scheduler. Tasks declare a `schedulePolicy`:

```json
"schedulePolicy": { "staleAfterSeconds": 900, "runWhen": "idle" }
```

The runtime (`tasks/runtime.py`) periodically evaluates each task's **staleness** (`evaluate_stale_schedules`, `_scheduled_item_is_current`) and, when the worker is **idle**, enqueues it into the durable `work_queue`. So the system is **freshness-driven**: work is queued when an artifact goes stale, not on a wall-clock cron.

How the "weekly" cadence emerges:
- `schedule-next-security-analysis` runs every **15 min** when idle; it queues `analyze-security` for any security whose summary file is **missing, empty, or ≥ 7 days old**. → each security gets re-analyzed roughly weekly, on a rolling basis (one at a time, not a thundering herd).
- `schedule-rate-portfolio` runs every **hour**; it queues stale securities and queues `rate-portfolio` **only when all summaries are fresh**. → the comparative pass runs once the whole universe has current research.
- `refresh-securities-universe` refreshes the universe snapshot when **≥ 12 h** stale.

The self-chaining is deliberate: **analyze → (summaries fresh) → rate-portfolio → next security**. Nothing is on a hardcoded dispatcher; the old hardcoded `ai:tick` job was removed in favour of this folder-task scheduler (see `seed_default_job_schedules` deleting `ai:tick` rows).

---

## 4. `analyze-security` — the research run

A multi-step, source-backed pipeline (files in `task_definitions/analyze-security/`, orchestrated by `task.js`):

1. **`resolve-security`** — resolve the target symbol to its identity/profile key.
2. **`load-profile` / `load-profile-summaries`** — load any existing profile and prior research summaries.
3. **`generate-profile`** (LLM) → **`fetch-profile-sources`** → **`save-generated-profile`** — build a factual profile and its sources.
4. **`generate-queries`** (LLM) → **`save-queries`** — generate bounded research queries (security-specific + external context).
5. **`fetch-query-sources`** — fetch source documents for the queries (`source_fetching.py` is the shared fetcher).
6. **`extract-query-findings` / `extract-context-findings`** (LLM) → **`save-query-findings`** — extract findings from the sources.
7. **`aggregate-query-findings`** — aggregate per-query findings.
8. **`distill-security-findings` / `distill-context-findings`** (LLM) — distill into security-specific and contextual insight.
9. **`generate-context-queries` → `validate-context-queries`** — a bounded second-pass for external/context context.
10. **`save-context-report` / `save-security-summary`** — write the context report and the security summary artifact.
11. **`write-security-summary`** (LLM) → **`finalize-security-report`** — final summary; **persists findings to mem0** (vector memory).

The output is a **summary artifact** per security (markdown under the artifacts dir) plus durable findings in **mem0** (`sentinel/ai/memory.py`, embedded via `database/memory_embeddings.py`). Later runs load prior summaries (`load-profile-summaries`, `load-query-source-summaries`), so research **accumulates** rather than starting cold.

---

## 5. Rating and write-back

- **`rate-security`** composes ~6 months of per-security research memory (from mem0 + summaries), analyzes it structurally, and produces the **0..1 rating** + rationale.
- **`rate-portfolio`** runs `compile-summaries → prepare-ratings → submit-ratings`: it rates the whole eligible universe **relative to itself** (the A > B > C comparative pass).
- **Write-back:** both POST to Sentinel's own HTTP API — **`POST /api/securities/preference`** with `{symbol, ai_research_multiplier, analysis}` (auth/base via `SENTINEL_BASE_URL`). `submit-ratings.py` posts each rating, **stops at the first failure** (the run is marked failed), and on full success writes `latest.json` atomically. The API updates `securities.ai_research_multiplier` + `ai_research_multiplier_analysis`.

So the loop closes: **research → rating → `securities` table → `AllocationCalculator` weights → planner → execution.**

---

## 6. The task runtime

`tasks/runtime.py` is a **durable subprocess execution runtime**:

- **`work_queue`** — durable queue of task runs; `enqueue_task`, `list_runs`, `get_run`, `stop_run`.
- **Worker loop** (`_worker_loop`, `_execute`) — pulls items and runs each task as a **subprocess** in its artifact cwd.
- **Callback bridge** (`_serve_bridge`, `_handle_call`) — task steps call back into Sentinel (HTTP API, LLM) through a bridge, so tasks don't need their own credentials/wiring.
- **Durable state** — `task_runs`, `task_run_events` (event stream), `task_run_checkpoints` (resumable).
- **Scheduling** — `sync_task_schedules` / `resync_task_schedules` register cron/freshness triggers with the shared APScheduler; `evaluate_stale_schedules` drives the freshness policy.
- **LLM** — `ai/llm.py` is an OpenAI-compatible client pointed at a **local inference router** (`ai_llm_base_url`, default `http://127.0.0.1:8080/v1`); `ai/tools.py` / `chat_tools.py` expose tools to the model.

Task definitions are **editable**: the bundled `task_definitions/` are overlaid into `$SENTINEL_HOME/tasks`, so the owner can change prompts/steps without touching Sentinel code. This is the "editable task runtime" — flexibility at the cost of a moving, file-based moving part.

---

## 7. Decay — ratings fade

`decay:ai_research_multipliers` (a **fixed** job, daily) nudges every rating whose analysis is **≥ 7 days old** toward **0.5** by factor **0.90** (`ai_research_multiplier_decay_factor`, `ai_research_multiplier_decay_interval_days`). At defaults an untouched rating gracefully fades over **~52 weeks**. This keeps a stale conviction from dominating the ideal portfolio forever, and complements the research pipeline (fresh research re-asserts a rating; decay removes the influence of abandoned ones).

---

## 8. What this means for `fire`

- **This is the subsystem that embodies "over-complicated."** Nine folder tasks, a freshness scheduler, a durable subprocess runtime with a callback bridge, mem0 vector memory, editable prompts/steps. It's powerful, but it's the most machinery in the system.
- **The open scope question** the owner flagged: keep the **editable folder-task flexibility** (prompts/steps changeable without recompiling), or **collapse to a fixed weekly AI pipeline** (one deterministic weekly run, far less runtime)? The proven *strategy* (universe → thesis → comparative ranking → rating) is independent of this choice — only the *execution machinery* differs.
- **What must survive regardless:** the rating scale and its `NULL`/0.5 semantics, the geopolitical decade-horizon analysis framing, the comparative A>B>C pass, the write-back into the universe, and the **decay** (it's a quiet safety/quality feature).
- **What `fire` could simplify:** the mem0 accumulation and macro-bucket track are optional depth; the freshness scheduler could become a plain weekly schedule; the callback bridge could become in-process calls.
- **The LLM dependency is local and OpenAI-compatible** — easy to keep, swap, or mock in `fire`.