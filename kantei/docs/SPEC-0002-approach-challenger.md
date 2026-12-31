# SPEC-0002: Approach Challenger pipeline

> **Status:** Implemented as amended by [ADR-0004](ADR-0004-read-only-review-cutover.md).

## 1. Purpose

A reviewer can find a real bug in an incremental lexer without asking
whether the product needs a lexer at all. For example, a best-effort
preview might only need to show a diff after an edit completes. The
challenger asks whether a different boundary would solve the same
problem with substantially less state or fewer ways to fail.

This is distinct from detecting defects or recommending local code
removal. Scale alone is not evidence against a design.

## 2. When it runs

- `kantei challenge` assesses every nonempty change. It uses the same Git
  targets as `run` without sharding, correctness or advisory critics,
  checkpoints or a decision log. A failed assessment returns `3`.
- `kantei run` uses `[approach].mode` from `.kantei.toml`. The default is
  `auto`. Set `always` to force assessment or `off` to disable it. The CLI
  flags `--approach` and `--no-approach` take precedence.
- In `run`, a challenger error appears in diagnostics but cannot turn
  a completed review into `incomplete`, even when forced. The independent
  [growth guard](CONTRACT-cli-and-output.md#4-finding--proof-invariants) can still require a pause.

### Automatic selection

The [gate](../src/approach_gate.rs) excludes test files, unchanged renames, generated and
excluded paths, vendored code, common documentation and configuration
formats, and whitespace changes with identical token sequences.
Manifests inform the assessment but do not count toward volume.

With no production additions the gate stays closed. If the filtered
patch shrinks overall, only `structural_mechanism` can open it.
A `fix_growth` assessment overrides both rules. Otherwise, any one of
these signals is enough:

1. **`volume_concentration`:** At least 500 added production lines in
   total, or at least 250 in one file with at least twice as many
   additions as deletions.
2. **`branch_density`:** A file adds at least 150 lines with at least
   0.14 branches per added line, or adds both a declaration of an enum
   with six or more variants and a dispatch construct.
3. **`structural_mechanism`:** A file adds at least 80 lines with that
   branch density or at least three nested branches. It also introduces
   a low-level operation, a loop with dispatch, a jump or state, or a
   combination of state and dispatch.
4. **`surface_expansion`:** New files each introduce at least three
   state types, but collectively have at most two other changed
   production files calling them. Use the remaining file count as an
   upper bound when it suffices. Otherwise require complete analysis
   of the candidates. Count distinct changed callers before limiting
   the examples in the context packet.

A state type has at least three fields or variants. For example, a
TypeScript interface with three properties qualifies, but a class with
two fields and a method does not. Structural facts
come from added lines in pinned source, not concatenated diff fragments.
Where syntax analysis is unavailable, volume still applies and branch
density uses a textual estimate. The gate is a heuristic, not proof
that the change needs a different design.

## 3. Design context

The Rust core prepares a JSON packet of at most 18 KiB. It can shorten
or omit evidence to fit. The shared repository rules are separate.

- `pr_intent`: up to 4 KiB of `--pr-context` and up to 30 commit subjects.
- `file_concentration`: up to 25 files ranked by additions, with branch
  density, state types and signals.
- `other_changes`: up to 25 other paths with Git status and previous
  names for renames. Even a test-only or configuration-only change
  has an identified target. `changed_files_total` counts all files
  before either list is shortened.
- `kagami_boundary_map`: changed symbols, external callers, language
  bridges, similar implementations and dead code.
- `new_surface_inventory`: public type declarations, route and low-level
  operations on eligible paths, and lines added to manifests.
- `repo_primitives`: excerpts from up to eight `Cargo.toml`, `package.json`,
  `go.mod` or `pyproject.toml` files at the pinned head. Root manifests
  and directories containing changed files take priority.

## 4. Proposal and defense

[Stage A](../prompts/approach-challenger.md) sees the design context and can inspect files and callers.
It does not receive raw unified diffs or the `git_diff` tool. It
looks for duplicated or inferred facts and asks whether the component
that knows the fact can deliver the required behavior directly.
It proposes at most two alternatives. Zero is a normal result.

Each proposal receives an independent [Stage B](../prompts/approach-steelman.md) review. This stage can
read the diff and test sources. It follows the same caller operation
through both designs, checks retained work and distinguishes a second
authority from a projection. It rejects alternatives that break a contract,
move the same complexity elsewhere or amount to local fixes. Kantei
publishes only upheld proposals. In `run`, a decision log can record
a dropped proposal as `approach_dropped`. Only valid rejections count
toward `candidates_dropped`, including reductions below the threshold.
An oversized proposal list or an upheld proposal without a defense is
an assessment error, not a rejection.

### Budgets

With the default 420-second review budget and default turn limits:

- Stage A gets up to 12 evidence turns.
- Stage B gets up to 14 per candidate, with at most two in parallel.
- Each stage gets up to 140 seconds within a shared 280-second budget.
  Waiting for a model slot and retrying on a configured fallback count
  against that budget. A stage needs five seconds left to start.

These defaults scale with the review limits. Override them in `[budgets]`
with `approach_stage_a_steps`, `approach_stage_b_steps`,
`approach_stage_timeout_secs` and `approach_total_timeout_secs`.
The remaining review time always limits the assessment.

## 5. Output contract

See the [CLI contract](CONTRACT-cli-and-output.md#standalone-architectural-challenge-kantei-challenge) for the envelope.
Each `approach_findings` entry has an `A-` ID, `blocking: false` and:

- `problem_statement` and `failure_class_risk`: the problem and the
  structural risk.
- `current_approach_cost`: `prod_loc`, `files` and `complexity_summary`.
- `proposed_alternative`: `summary`, `abstraction_boundary`,
  nonempty `grounded_primitives` and `implementation_sketch`.
- `tradeoffs`: compromises the alternative requires.
- `estimated_reduction`: `loc_reduction_pct`, `state_reduction_pct`,
  `eliminates_failure_class` and `rationale`. At least one percentage
  must be 50 or higher unless the alternative eliminates a failure class.
  The rationale compares the same mechanism before and after or
  explains why the failure cannot recur. Estimates are reviewer
  judgments, not measurements by the tool.
- `steelman_defense_considered`: nonempty `strongest_defense` and
  `why_alternative_still_wins`.

## 6. Calibration

The [historical suite](BENCHMARK-golden-suite.md) and follow-up cases distinguish trigger rate
from usefulness. The targets are design alternatives for hand-built
parsers or path traversal where established primitives suffice, but
no findings for proportionate OS observers, isolation across crates or
a full transport migration. Small control changes should not trigger
inference in automatic mode.
