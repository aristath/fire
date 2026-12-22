# Planner timing score — proposal

Status: implemented.

Revision (user decision): the conviction gate reads the `convictions`
research rating, not the opportunity score. `Entry::conviction()`'s own
doc comment always claimed the research rating; the code read the
opportunity score instead. With opportunity leaving the planner, the gate
finally reads what it names. Gate logic and thresholds are unchanged.

## Intent

The planner stops computing its own timing score. The timing pipeline
already consumes conviction, opportunity, contrarian and the position as
inputs and stores one moment-score per security in `timings`; that stored
score becomes the planner's single source for "when". Everything about how
the planner works stays as it is: conviction still gates, sleeves still
derive from one score, sells still come only from the existing rules.

The opportunity and contrarian pipelines are untouched. They feed the
timing pipeline; the planner simply stops reading them directly.

## Current state (verified in `src/planner.rs`)

- `effective_timing(opportunity, contrarian, weight)` blends the two scores
  into the number that orders buys and derives the sleeve.
- `Entry` carries `opportunity: Option<f64>` and
  `contrarian: Option<f64>`; the planner job fills them from the
  `opportunities` and `contrarian_signals` tables.
- Two knobs mix the blend: `planner_timing_contrarian_weight` (0.5) and
  `planner_priority_contrarian_weight_pct` (25.0). They exist only to tune
  the inputs being replaced.
- The sleeve threshold (`DEFAULT_MIN_OPP_SCORE` 0.55) and the addon
  threshold (0.75) are calibrated against the blended score's 0..1 scale.
  The timing score lives on the same scale, so the thresholds carry over.
- `src/timings.rs` already exposes `load_timings(&conn)`; the table holds
  `conid, score, reasoning, as_of` and today has a row for all 19 names.

## Changes

1. **Input.** `Entry` carries `timing: Option<f64>` instead of the two
   scores. The planner job fills it from `timings::load_timings`.
2. **Consumers.** `effective_timing` disappears; its consumption sites
   (sleeve derivation, buy ordering, sell ranking, priority) read
   `timing.unwrap_or(0.5)`. A name with no timing row is neutral for
   ordering: no gate, no sell trigger, no sleeve change on absence.
   `Entry::conviction()` reads the conviction research rating
   (`convictions.score`, 0.5 when fire has none) instead of the
   opportunity score; the gate logic, the funding bias and the recorded
   `rec_conviction` keep their shapes.
3. **Knobs removed.** Both blend constants, their defaults, and their
   `PlanParams` fields go, and the stored settings rows are deleted with
   them. `calculate_priority` keeps its score modulation with the old
   default weight fixed in place (0.25), so priority ordering behaves
   exactly as it does today. Neither knob is rendered in the UI today,
   so the card does not change.
4. **Tests.** Planner tests that built the blend now build a timing value;
   a new test pins the neutral-0.5 behaviour for a missing row; a new test
   pins the conviction gate on the research rating; the sleeve and priority
   tests keep their thresholds and re-derive expectations from the timing
   score.

## Out of scope

- The timing, opportunity and conviction pipelines and their prompts.
- The conviction gate, sell rules, lot sizing, minimum trade, cooldowns.
- UI columns: the table keeps showing what it shows today.

## Verification

- Worktree, test-first, the usual review loop until two clean reviews.
- Live: run the planner once and diff the plan against the previous run.
  Expect ordering and sleeve membership to move where the timing score
  disagrees with the old blend — today's scores span 0.38–0.65, so some
  names will change sleeve. That movement is the feature, not a bug.

## Risk

The old blend averaged an agent judgment with a deterministic signal; the
timing score is one agent judgment per 24h. A bad judgment now moves a
name's sleeve for up to a day with no second signal to balance it. The
freshness rule (24h) and the conviction gate are the only brakes; both
are pre-existing and unchanged.
