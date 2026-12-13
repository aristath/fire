# fire — Implementation Plans

The agreed record of **how we are building `fire`** — developed one topic at a
time: discuss a topic until it is settled, write it up here, then move to the
next. It sits alongside [`../analysis/`](../analysis/) (what Sentinel *does*) and
[`../design/`](../design/) (the rationale); these docs hold the *build decisions*.

## The process

1. Pick the next topic (core → end).
2. Discuss it extensively until it is agreed.
3. Capture it as a numbered doc here.
4. On to the next.

Nothing gets written up until it has been discussed and agreed — these docs hold
decisions, not half-formed proposals.

## Topic map (tentative — order and grouping are open to change)

Login / authentication is **done and proven**. From there, foundation upward:

| # | Topic | Covers |
|---|---|---|
| 00 | Foundation | runtime shape, core loop, component boundaries |
| 01 | Broker layer | the IBKR seam — every operation fire needs |
| 02 | **Data layer** ← *we are here* | SQLite schema, what we sync, idempotency |
| 03 | Strategy | contrarian timing + AI conviction → scores |
| 04 | Portfolio & planner | ideal portfolio, rebalancing, lifecycle exits |
| 05 | Execution | order submission, reconciliation, safety gates |
| 06 | Settings & runtime | config, scheduling, market hours |
| 07 | Web UI | Axum + Alpine control plane |
| 08 | MCP server | the agent / tool surface |
| 09 | Backtester | replay the planner over history |
| 10 | Deployment & ops | running it for real, permanence |

Each topic becomes its own doc (`00-foundation.md`, `01-broker.md`, …) once we
have agreed it. The open scope questions (SQLite driver, task runtime, settings
surface, peripheral subtraction) get folded into the topic they belong to.