# ADR-0001: Critic and falsifier routing and independence

> **Status:** Implemented as amended by [ADR-0004](ADR-0004-read-only-review-cutover.md).
> **Date:** 2026-11-27 (amended 2026-12-31)

## 1. Context

The [audit of 616 review threads](INVESTIGATION-mekugi-devin-findings.md) found that local control flow
produced much more noise than cross-file contract or security findings.
A reviewer asked to check its own work tends to defend the finding.
Reviewers without context about earlier fixes can also contradict prior
decisions. More model calls alone do not solve either problem.

## 2. Decision

Use one backend per review. Each stage receives a fresh role and task,
not another reviewer's conversation. Reuse the common input prefix and
provider cache where possible. Different providers are not required
for independence.

Both backends use the `default` service tier unless explicitly configured.
The built-in models are `gpt-6.3-astra` at medium effort for OpenAI and
`opus` at high effort for Claude.
The falsifier uses the primary model unless overridden. The challenger
uses the primary model for both stages. See the [inference settings](CONTRACT-cli-and-output.md#repository-inference-defaults)
for profile and repository defaults.

Do not switch providers merely because credentials exist. An explicit
fallback can retry a review only if every shard hit a rate limit and
there are no other blocking errors or retained candidates. A standalone
challenge can switch on a rate limit during its proposal stage. The
original deadline applies. Report the actual backend and model settings.

## 3. Stage inputs

All reviewers receive [shared rules](../prompts/shared.md), bounded engineering conventions
from the pinned head and [read-only Code Mode](ADR-0003-runtime-split-and-code-mode.md).

- [Shard](../prompts/blocking.md) and [cross-boundary](../prompts/cross-boundary.md) critics see source changes, caller evidence and
  a task excerpt. The intended task helps detect omissions in a new
  feature. Critics do not receive earlier decisions or peer drafts.
- [Falsifiers](../prompts/falsifier.md) evaluate one candidate per invocation. They see the full
  task context and prior correctness decisions, not sibling candidates.
- The [advisory critic](../prompts/advisory.md) can check existing helpers and boundaries against
  source, documentation, tests, project rules and deterministic Kagami
  candidates. It does not adjudicate blockers.
- The [Approach Challenger](SPEC-0002-approach-challenger.md) separates proposing an alternative without
  raw diff hunks from defending the current design with the diff.

## 4. Proof and budgets

Validate file and line ranges at the pinned head before deduplication.
Deduplicate before falsification. Consider at most three
`local_control_flow` candidates per file. All blocking channels need the
same proof: a `reachability_trace` corroborated against the pinned head.
Neither a proposed test nor a project convention suffices on its own.

The default 420-second review budget begins after preflight. The critic
deadline defaults to 65% of that time. Falsifiers can use the remaining
review time. Evidence turn defaults are 24 per shard, 36 for the
cross-boundary critic, six for advisory and 14 per falsifier. A turn can
batch source lookups. See the [CLI contract](CONTRACT-cli-and-output.md) for overrides, coverage
rules, usage counters and verdicts. A missing required assessment means
`incomplete`, not a clean review.

## 5. Round-to-Round Decision-Log Schema (`--decision-log`)

Reuse one `kantei.decision-log.v1` file per change. `rounds` counts
recorded reviews. The latest review pins enable net production growth
comparisons on follow-up rounds (see [ADR-0004](ADR-0004-read-only-review-cutover.md)).
For example, after a first review with one trace-backed finding:

```json
{
  "schema_version": "kantei.decision-log.v1",
  "rounds": 1,
  "baseline_prod_loc_added": 100,
  "last_verdict": "blocking",
  "last_blocking_count": 1,
  "last_review": {
    "base_sha": "0000000000000000000000000000000000000000",
    "head_sha": "1111111111111111111111111111111111111111",
    "prod_lines_added": 100,
    "prod_net_loc_delta": 40
  },
  "entries": [
    {
      "round": 1,
      "finding_id": "F-001",
      "file": "src/items.rs",
      "summary": "Export drops empty items",
      "outcome": "reported",
      "prod_loc_added": 100,
      "recorded_at": "2026-11-27T00:00:00Z"
    }
  ]
}
```

### Decision-Log Invariants

1. **Correctness outcomes:** `reported` (written by Kantei), `fixed`,
   `accepted_tradeoff`, `intentional_scope`, `dismissed_fp`, `superseded`.
2. **Earlier decisions:** The Falsifier checks a candidate against the
   correctness decisions, including `fixed`, `accepted_tradeoff` and
   `intentional_scope`. A change that reverses a prior decision needs
   an explicit new requirement in the PR context. Otherwise reject it
   with `contradicts_prior_round`. Private annotations on existing
   entries stay in the file but do not enter inference.
3. **Repeated reports:** A `reported` blocker on the same file in each
   of the last three completed rounds stops the next review before
   inference. A gap resets the streak. Multiple findings on one file
   count once per round. Other outcomes do not count.
4. **Growth:** The [growth guard](CONTRACT-cli-and-output.md#4-finding--proof-invariants)
   compares adjacent rounds and can pause fixes after review. It
   depends on production growth, not blockers or test results.

## 6. Calibration and alternatives

Use repeated trials against [pinned cases](BENCHMARK-golden-suite.md) to measure defect recall,
false positives, decision reversals and net code growth after fixes.
The original calibration targets were at least 85% recall for known
P0/P1 contract, security and concurrency defects, at most 2% blocking
false positives on clean and stacked changes, and no contradictions
on follow-up reviews. These are evaluation goals, not measured results.

The original design considered cross-provider pairs and majority votes.
Those approaches require more credentials or inference calls without
ensuring that reviewers challenge a shared assumption. The current
design instead isolates the evidence and role for each judgment.
A single-prompt self-check would lose that separation. Withholding
task intent entirely would hide missing behavior.
