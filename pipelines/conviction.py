#!/usr/bin/env python3
"""The conviction pipeline: fire's code, walking the list.

One run walks fire's universe (holdings plus watchlist), skips every security
whose stored conviction is recent enough, and for each stale one launches a pi
session that goes online, researches the company's 10-year prospects for a
retirement portfolio, and saves the verdict through fire's own tool
(`save_conviction`). The session is given the security's full definition by
substitution into the prompt, so it never has to guess an identity.

The verdict is slow by nature — a decade's outlook, not a moment's — so the
freshness window is a week, not days.

Nothing here can crash the caller. Every failure is logged and the run
continues to the next security; whatever did not land is stale again by the
next trigger, and the next trigger retries it. Staleness is the only retry
state there is.

Arguments: optional JSON on stdin, e.g. {"conids": [35162453]} to rate only
some securities (used by on-demand runs). No arguments: the whole universe.
"""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

# A stored conviction younger than this is good enough; older (or missing)
# means this run rates it. A decade's outlook moves on a week scale at most:
# seven days, by decision.
FRESHNESS_SECS = 7 * 24 * 3600

# Breathing room between sessions: one pi session at a time, a minute apart.
PAUSE_SECS = 60

# A research session does real reading; bound it so one stuck session cannot
# swallow the run.
SESSION_TIMEOUT_SECS = 3600

WORK_ROOT = Path(os.environ.get("FIRE_WORK", str(Path.home() / "fire-work")))
MCP = os.environ.get("FIRE_MCP", "fire-mcp")
AGENT = os.environ.get("FIRE_AGENT", "pi")
# The tool surface a rating session may declare: fire's tools plus the two
# built-ins it needs to look things up. Everything else pi knows about (other
# MCP servers included) stays connected but undeclared, so a rating session
# can only do rating work.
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
# questions are the decade's questions; the calibration anchors make one score
# mean the same thing as another.
PROMPT = """We have this security in our portfolio:

{{security}}

Go online and look at various sources. Analyse the 10-year prospects of the company. Its current economics are not important. The day-to-day movements are not important. Minor fluctuations are not important. What matters is the long-term, 10-year prospects of the company. Does it have a vision? Does it have a plan? Do recent and evolving macroeconomic and geopolitical things affect its 10-year-long prospects? Things that are transient don't matter. Is the company making any moves to get ahead? Is it working towards getting better?

Do you think that this company is a good investment for the next decade? Rate it from 0 to 1 for a 10-year investment/retirement portfolio: 0.5 neutral, above 0.5 leans own, below 0.5 leans avoid. If the research yields nothing reliable, save nothing.

Save by writing the judgment as JSON to judgment.json in your working directory — keys: conid (exactly as in the definition), score (the 0..1 number), rationale (a few sentences of prose saying what earns the rating and what would move it up or down). Then save it in bash: {{save_cmd}} save-conviction < judgment.json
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


def conviction_moments() -> dict:
    """conid -> when its stored conviction was learned. Empty when the read
    fails: everything is then stale, and the next trigger retries."""
    try:
        result = subprocess.run(
            [MCP, "get-convictions"], capture_output=True, text=True, timeout=60
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        log(f"get-convictions could not run: {error}")
        return {}
    if result.returncode != 0:
        log(f"get-convictions failed: {result.stderr.strip()}")
        return {}
    try:
        rows = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        log(f"get-convictions returned unparseable output: {error}")
        return {}
    if not isinstance(rows, list):
        return {}
    return {row.get("conid"): row.get("updated_at") for row in rows if isinstance(row, dict)}


def is_stale(row: dict, moments: dict, now: int) -> bool:
    updated = moments.get(row.get("conid"))
    return updated is None or (now - updated) > FRESHNESS_SECS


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


def rate_one(row: dict) -> None:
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
        log("argument 'conids' was not a list, rating the whole universe")
        wanted = None

    rows = universe()
    if not rows:
        log("universe is empty or unreadable; nothing to do")
        return 0

    moments = conviction_moments()
    stale = [row for row in rows if is_stale(row, moments, int(time.time()))]

    if wanted is not None:
        allowed = set(wanted)
        stale = [row for row in stale if row.get("conid") in allowed]

    log(f"universe {len(rows)}, stale {len(stale)}")
    for index, row in enumerate(stale):
        if index:
            time.sleep(PAUSE_SECS)
        try:
            rate_one(row)
        except Exception as error:  # noqa: BLE001 - one bad item must not end the run
            log(f"conid {row.get('conid')}: unexpected failure: {error}")
    log("conviction pipeline run finished")
    return 0


if __name__ == "__main__":
    sys.exit(main())
