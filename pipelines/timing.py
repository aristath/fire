#!/usr/bin/env python3
"""The timing pipeline: fire's code, judging the moment.

fire keeps three judgments per security, each answering its own question:
conviction judges what is worth owning (quality guard, weekly), opportunity
judges whether the name is relatively cheap right now (days), and the
deterministic contrarian signal measures the state of the price. This
pipeline is the fourth instrument: for each stale security it launches a pi
session that reads all three, looks at the world online, and judges the
moment — is NOW favorable or hostile to deploying cash into this name, or
to reducing it? The score is bidirectional: 0.00-0.19 strong sell, 0.20-0.39
sell, 0.40-0.60 hold (neutral), 0.61-0.80 buy, 0.81-1.00 strong buy.

The session gets the security's definition, the three judgments with their
prose, the position context, and the previous timing judgment for reference
— it may build on it or revise it, but judges independently. It saves
through fire's own tool (`save-timing`), whose validation is the write door.

The moment is the most perishable judgment fire keeps: the freshness window
is one day, not three.

Nothing here can crash the caller. Every failure is logged and the run
continues to the next security; whatever did not land is stale again by the
next trigger, and the next trigger retries it. Staleness is the only retry
state there is.

Arguments: optional JSON on stdin, e.g. {"conids": [35162453]} to judge only
some securities (used by on-demand runs). No arguments: the whole universe.
"""

import json
import os
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

# A stored judgment younger than this is good enough; older (or missing) means
# this run judges it. The moment moves on a day scale: one day, by decision.
FRESHNESS_SECS = 24 * 3600

# Breathing room between sessions: one pi session at a time, a minute apart.
PAUSE_SECS = 60

# A research session does real reading; bound it so one stuck session cannot
# swallow the run.
SESSION_TIMEOUT_SECS = 3600

WORK_ROOT = Path(os.environ.get("FIRE_WORK", str(Path.home() / "fire-work")))
AGENT = os.environ.get("FIRE_AGENT", "pi")
# The fire-mcp binary reads go through: same env knob as the prompt's write
# path, so a scheduled run and a manual run agree on which binary they use.
MCP = os.environ.get("FIRE_MCP", "fire-mcp")
# The tool surface a judging session may declare: fire's tools plus the two
# built-ins it needs to look things up. Everything else pi knows about (other
# MCP servers included) stays connected but undeclared, so a judging session
# can only do judging work.
SESSION_TOOLS = os.environ.get("FIRE_SESSION_TOOLS", "bash,read")

# The fire-mcp binary a session invokes through bash. One-shot pi sessions
# never see MCP tools: pi freezes the request's tool list before the
# background connect finishes, so a single-request session cannot wait for a
# server. The write contract is therefore the CLI, same door, same validation.
FIRE_MCP_BIN = os.environ.get("FIRE_MCP") or str(
    Path(__file__).resolve().parents[1] / "target" / "debug" / "fire-mcp"
)


# The prompt lives here, with the pipeline that uses it: one file, one thing.
# Four placeholders: the security's definition, what fire believes today
# (conviction, opportunity, contrarian, position), the previous judgment for
# reference, and the save command. The band scale is fixed — one score means
# the same thing across securities and across runs.
PROMPT = """Judge one security for one question: is NOW a good time to buy it, hold it, or sell it?

{{security}}

What fire believes today:

{{beliefs}}

Previous timing judgment, for reference: {{previous}}. Judge independently — you may build on it or revise it, but the judgment is yours, from today's world.

The question is the MOMENT — not the company, not the valuation. Conviction already judged whether the business is worth owning for a decade; opportunity already judged whether the price is relatively cheap. You judge whether this moment is favorable or hostile to deploying cash into this name — or to reducing a holding in it.
Our investments are long-term (more than 3 years), we do not do fast trades, so "buy now and sell next week" is not what we're after. Judge the moment as a long-term holder would: a panic washout is a favorable entry moment precisely because we are not selling next week, and a euphoric top is an unfavorable one even for the most patient buyer. The reasons behind a judgment must be durable, not day-to-day noise — but the sell bands mean "the moment is hostile, reduce exposure," not "disown the name forever": whether a business stays owned for the long term is conviction's question, not yours.

Go online: the current price and its recent moves, news since the data above was gathered, market and sector conditions, upcoming catalysts (earnings dates, ex-dividend dates). Then score 0..1 on this fixed scale:

- 0.00-0.19 strong sell — the moment is hostile; if held, reduce; if not held, stay away.
- 0.20-0.39 sell — unfavorable; better moments likely lie ahead.
- 0.40-0.60 hold — no edge either way.
- 0.61-0.80 buy — a favorable moment to deploy.
- 0.81-1.00 strong buy — a rare, clearly favorable moment.

Most moments are holds. The buy and sell bands are for the genuinely favorable and the genuinely hostile: a strong buy is a capitulation washout with the seller panic visibly spent; a strong sell is an active collapse with no floor forming.

Do not take into account what other analysts say regarding BUY/SELL/HOLD — their verdicts are herd noise. Their numbers are data: price targets, estimates, dates and figures remain evidence. You need to make your own judgements. If you cannot judge with real data, save nothing.

Save by writing the judgment as JSON to judgment.json in your working directory — keys: conid (exactly as in the definition), score (the overall 0..1 number), reasoning (one or two sentences). Then save it in bash: {{save_cmd}} save-timing < judgment.json
"""


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def read_args() -> dict:
    """Optional JSON arguments on stdin; empty when none are given."""
    if sys.stdin.isatty():
        return {}
    try:
        raw = sys.stdin.read()
    except OSError:
        return {}
    raw = raw.strip()
    if not raw:
        return {}
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError as error:
        log(f"arguments were not JSON, ignoring them: {error}")
        return {}
    return parsed if isinstance(parsed, dict) else {}


def mcp_read(command: str) -> list:
    """One fire-mcp read, parsed as JSON. Empty on any failure: the caller
    then judges with what it has."""
    try:
        result = subprocess.run(
            [MCP, command], capture_output=True, text=True, timeout=60
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"{command} could not run: {error}")
        return []
    if result.returncode != 0:
        log(f"{command} failed: {result.stderr.strip()}")
        return []
    try:
        rows = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        log(f"{command} returned unparseable output: {error}")
        return []
    return rows if isinstance(rows, list) else []


def by_conid(rows: list) -> dict:
    return {row.get("conid"): row for row in rows if isinstance(row, dict)}


def iso(ts) -> str:
    """A Unix moment in UTC, human-readable for the prompt."""
    if not isinstance(ts, (int, float)) or ts <= 0:
        return "unknown"
    return datetime.fromtimestamp(ts, tz=timezone.utc).strftime("%Y-%m-%d")


def beliefs_block(row: dict, conid: int, convictions: dict, opportunities: dict,
                  signals: dict, positions: dict) -> str:
    """The three judgments and the position, in prose the session can read."""
    conviction = convictions.get(conid)
    opportunity = opportunities.get(conid)
    signal = signals.get(conid)
    position = positions.get(conid)

    parts = []
    if conviction:
        parts.append(
            f"- Conviction — the quality guard (LLM, as of {iso(conviction.get('updated_at'))}): "
            f"{conviction.get('score')} — \"{conviction.get('rationale')}\""
        )
    else:
        parts.append("- Conviction — no stored judgment yet")

    if opportunity:
        parts.append(
            f"- Opportunity — is it relatively cheap right now (LLM, as of {iso(opportunity.get('fetched_at'))}): "
            f"{opportunity.get('score')} — \"{opportunity.get('reasoning')}\""
        )
    else:
        parts.append("- Opportunity — no stored judgment yet")

    if signal:
        bundle = signal.get("bundle") or {}
        parts.append(
            "- Contrarian — the deterministic price signal (computed {iso(signal.get('computed_at'))}): "
            f"{signal.get('score')} — drawdown {bundle.get('dd252')}, RSI14 {bundle.get('rsi14')}, "
            f"momentum 20d/60d/120d {bundle.get('mom20')}/{bundle.get('mom60')}/{bundle.get('mom120')}, "
            f"volume surge {bundle.get('vol_surge')}, dip {bundle.get('dip_score')}, "
            f"capitulation {bundle.get('capitulation_score')}, cycle_turn {bundle.get('cycle_turn')}, "
            f"freefall_block {bundle.get('freefall_block')}"
        )
    else:
        parts.append("- Contrarian — no computed signal yet")

    if position:
        parts.append(
            f"- Position: held, {position.get('quantity')} units, average cost "
            f"{position.get('average_cost')} {position.get('currency')}, last price "
            f"{position.get('market_price')} {position.get('currency')}"
        )
    else:
        parts.append("- Position: not held")
    return "\n".join(parts)


def build_prompt(row: dict, conid: int, convictions: dict, opportunities: dict,
                 signals: dict, positions: dict, timings: dict) -> str:
    definition = json.dumps(
        {
            "conid": row.get("conid"),
            "symbol": row.get("symbol"),
            "name": row.get("long_name"),
            "isin": row.get("isin"),
            "venue": row.get("exchange"),
            "currency": row.get("currency"),
        }
    )
    beliefs = beliefs_block(row, conid, convictions, opportunities, signals, positions)
    prior = timings.get(conid)
    previous = (
        f"as of {iso(prior.get('as_of'))}, score {prior.get('score')} — \"{prior.get('reasoning')}\""
        if prior
        else "none — this is the first timing judgment"
    )
    return (
        PROMPT.replace("{{security}}", definition)
        .replace("{{beliefs}}", beliefs)
        .replace("{{previous}}", previous)
        .replace("{{save_cmd}}", FIRE_MCP_BIN)
    )


def judge_one(row: dict, conid: int, prompt: str) -> None:
    """Launch one agent session for one stale security."""
    workdir = WORK_ROOT / "securities" / str(conid) / "timing"
    workdir.mkdir(parents=True, exist_ok=True)
    try:
        session = subprocess.run(
            [AGENT, "--print", "--tools", SESSION_TOOLS, prompt],
            cwd=workdir,
            capture_output=True,
            text=True,
            timeout=SESSION_TIMEOUT_SECS,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"conid {conid} ({row.get('symbol')}): session failed: {error}")
        return
    if session.returncode != 0:
        log(
            f"conid {conid} ({row.get('symbol')}): session exited "
            f"{session.returncode}: {session.stderr.strip()[-400:]}"
        )
        return
    log(f"conid {conid} ({row.get('symbol')}): session finished")


def main() -> int:
    args = read_args()
    wanted = args.get("conids")
    if wanted is not None and not isinstance(wanted, list):
        log("argument 'conids' was not a list, judging the whole universe")
        wanted = None

    rows = mcp_read("get-securities")
    if not rows:
        log("universe is empty or unreadable; nothing to do")
        return 0

    timings = by_conid(mcp_read("get-timings"))
    now = int(time.time())
    stale = [
        row
        for row in rows
        if (timings.get(row.get("conid")) or {}).get("as_of") is None
        or (now - (timings.get(row.get("conid")) or {}).get("as_of", 0)) > FRESHNESS_SECS
    ]

    if wanted is not None:
        allowed = set(wanted)
        stale = [row for row in stale if row.get("conid") in allowed]

    log(f"universe {len(rows)}, stale {len(stale)}")

    convictions = by_conid(mcp_read("get-convictions"))
    opportunities = by_conid(mcp_read("get-opportunities"))
    signals = by_conid(mcp_read("get-signals"))
    positions = by_conid(mcp_read("get-positions"))

    for index, row in enumerate(stale):
        conid = row.get("conid")
        if index:
            time.sleep(PAUSE_SECS)
        try:
            prompt = build_prompt(row, conid, convictions, opportunities,
                                  signals, positions, timings)
            judge_one(row, conid, prompt)
        except Exception as error:  # noqa: BLE001 - one bad item must not end the run
            log(f"conid {conid}: unexpected failure: {error}")
    log("timing pipeline run finished")
    return 0


if __name__ == "__main__":
    sys.exit(main())
