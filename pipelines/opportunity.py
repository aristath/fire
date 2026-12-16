#!/usr/bin/env python3
"""The opportunity pipeline: fire's code, walking the list.

One run walks fire's universe (holdings plus watchlist), skips every security
whose stored opportunity judgment is recent enough, and for each stale one
launches a pi session that reasons online about whether NOW is a good time to
buy — or whether the stock is too high — and saves the judgment through fire's
own tool (`save_opportunity_score`). The session is given the security's full
definition by substitution into the prompt, so it never has to guess an
identity.

The judgment is perishable by nature: it is about this moment, not a forever
grade, so the freshness window is days, not minutes.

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
from pathlib import Path

# A stored judgment younger than this is good enough; older (or missing) means
# this run judges it. The question is about now, but "now" moves on a day
# scale: three days, by decision.
FRESHNESS_SECS = 72 * 3600

# Breathing room between sessions: one pi session at a time, a minute apart.
PAUSE_SECS = 60

# A research session does real reading; bound it so one stuck session cannot
# swallow the run.
SESSION_TIMEOUT_SECS = 3600

WORK_ROOT = Path(os.environ.get("FIRE_WORK", str(Path.home() / "fire-work")))
MCP = os.environ.get("FIRE_MCP", "fire-mcp")
AGENT = os.environ.get("FIRE_AGENT", "pi")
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
# One placeholder, filled with the security's definition as JSON — the only
# thing the session needs: identity to research, conid to save against. The
# dimension names are fixed (the write door checks them) and the calibration
# anchors make one score mean the same thing as another.
PROMPT = """Judge one security for one question: is NOW a good time to buy it, or is it too high? Buy low, sell high.

{{security}}

Score each dimension 0..1 and weigh them into one overall score 0..1:

- fair_value: price vs independent worth estimates (targets, DCF).
- peers: vs comparable companies and industry.
- own_history: vs its own published past.
- fundamental_momentum: revenue, earnings, guidance — improving or deteriorating.
- tailwind: sector and macro forces over years, not days.
- entry_timing: a dip to buy into, or a move already happened.

Above 0.5 leans buy; 0.8+ screaming buy; below 0.3 too high. If no reliable data exists, save nothing.

Save by writing the judgment as JSON to judgment.json in your working directory — keys: conid (exactly as in the definition), score (the overall 0..1 number), reasoning (one or two sentences), dimensions (an object with the six keys, each {"score": 0..1, "reasoning": one sentence}). Then save it in bash: {{save_cmd}} save-opportunity < judgment.json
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


def universe() -> list:
    """Fire's universe, via fire's own tool."""
    try:
        result = subprocess.run(
            [MCP, "get-securities"], capture_output=True, text=True, timeout=60
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"get-securities could not run: {error}")
        return []
    if result.returncode != 0:
        log(f"get-securities failed: {result.stderr.strip()}")
        return []
    try:
        rows = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        log(f"get-securities returned unparseable output: {error}")
        return []
    return rows if isinstance(rows, list) else []


def judgment_moments() -> dict:
    """conid -> when its stored judgment was learned. Empty when the read
    fails: everything is then stale, and the next trigger retries."""
    try:
        result = subprocess.run(
            [MCP, "get-opportunities"], capture_output=True, text=True, timeout=60
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"get-opportunities could not run: {error}")
        return {}
    if result.returncode != 0:
        log(f"get-opportunities failed: {result.stderr.strip()}")
        return {}
    try:
        rows = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        log(f"get-opportunities returned unparseable output: {error}")
        return {}
    if not isinstance(rows, list):
        return {}
    return {row.get("conid"): row.get("fetched_at") for row in rows if isinstance(row, dict)}


def is_stale(row: dict, moments: dict, now: int) -> bool:
    fetched = moments.get(row.get("conid"))
    return fetched is None or (now - fetched) > FRESHNESS_SECS


def build_prompt(row: dict) -> str:
    """The prompt with this security's definition substituted in as JSON."""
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
    return PROMPT.replace("{{security}}", definition).replace("{{save_cmd}}", FIRE_MCP_BIN)


def judge_one(row: dict) -> None:
    """Launch one agent session for one stale security."""
    workdir = WORK_ROOT / "securities" / str(row["conid"])
    workdir.mkdir(parents=True, exist_ok=True)
    try:
        session = subprocess.run(
            [AGENT, "--print", "--tools", SESSION_TOOLS, build_prompt(row)],
            cwd=workdir,
            capture_output=True,
            text=True,
            timeout=SESSION_TIMEOUT_SECS,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"conid {row['conid']} ({row.get('symbol')}): session failed: {error}")
        return
    if session.returncode != 0:
        log(
            f"conid {row['conid']} ({row.get('symbol')}): session exited "
            f"{session.returncode}: {session.stderr.strip()[-400:]}"
        )
        return
    log(f"conid {row['conid']} ({row.get('symbol')}): session finished")


def main() -> int:
    args = read_args()
    wanted = args.get("conids")
    if wanted is not None and not isinstance(wanted, list):
        log("argument 'conids' was not a list, judging the whole universe")
        wanted = None

    rows = universe()
    if not rows:
        log("universe is empty or unreadable; nothing to do")
        return 0

    moments = judgment_moments()
    stale = [row for row in rows if is_stale(row, moments, int(time.time()))]

    if wanted is not None:
        allowed = set(wanted)
        stale = [row for row in stale if row.get("conid") in allowed]

    log(f"universe {len(rows)}, stale {len(stale)}")
    for index, row in enumerate(stale):
        if index:
            time.sleep(PAUSE_SECS)
        try:
            judge_one(row)
        except Exception as error:  # noqa: BLE001 - one bad item must not end the run
            log(f"conid {row.get('conid')}: unexpected failure: {error}")
    log("opportunity pipeline run finished")
    return 0


if __name__ == "__main__":
    sys.exit(main())
