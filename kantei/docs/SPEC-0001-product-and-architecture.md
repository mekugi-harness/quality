# SPEC-0001: Product and architecture

> **Status:** Implemented as amended by [ADR-0004](ADR-0004-read-only-review-cutover.md).

## 1. Purpose

Kantei checks drafts against the user's original words before work starts.
Once a change exists, it reviews the diff independently of the coding
session that produced it. Neither review should reward more guards,
fallback paths or abstractions for hypothetical failures.

The [original audit](INVESTIGATION-mekugi-devin-findings.md) found that repeated reviews could make
the problem worse. Without caller context, a reviewer could ask for checks
that the caller already performed. Without prior decisions, a later review
could ask the author to undo the previous fix. Kantei separates proposing
a defect from trying to disprove it and lets a change carry a decision log.

## 2. Responsibilities

- **Kantei** prepares inputs, runs inference, checks evidence and reports
  results. Intent review sees the conversation text from the active
  session and the supplied drafts. Diff reviewers can inspect pinned
  revisions. Neither can edit files or run shell commands.
- **[Kagami](../../kagami/README.md)** owns offline source analysis. Kantei embeds it in memory
  without its CLI or disk caches. Trees, language bridges and source
  spans supply evidence, not a compiler's guarantee of reachability.
- **Developers, agents and CI** build and test changes, reproduce
  suspected failures and decide what to fix or merge. They can use
  **[Togi](../../togi/README.md)** separately to check layout on a trusted build.

Read-only refers to the reviewed checkout and index. See the
[side-effect guarantees](CONTRACT-cli-and-output.md#side-effect-guarantees) for temporary Git
objects, local filters, checkpoints and the optional decision log.

## 3. Entry points

- `intent` checks a plan, ADR or spec for material differences from the
  user's request, including unrequested restrictions and omissions.
- `plan` previews shard coverage and exclusions without inference.
- `evidence` reports changed boundaries, newly dead symbols, structural
  matches and document diagnostics offline. A match is not necessarily
  new or removable.
- `challenge` assesses the design without running a correctness review.
- `run` returns findings, coverage and a correctness verdict.
- `doctor` checks the [host prerequisites](SPEC-0003-doctor-and-browser-ui.md) for inference.

The four diff commands (`plan`, `evidence`, `challenge` and `run`) accept
Git refs, a staged or working-tree snapshot, or a unified patch.
See the [CLI contract](CONTRACT-cli-and-output.md) for inputs, report fields and exit codes.

## 4. Review pipeline

`intent` runs a single [intent reviewer](../prompts/intent.md) without tools. It treats user
messages as the source of requirements, not the planner’s summary. Kantei
verifies quoted evidence against the original messages and drafts. A
failed review or invalid citation cannot produce an aligned verdict.

Diff review (`run`) uses a different pipeline:

1. Pin the base and head. Build the diff and collect Kagami evidence.
   Read bounded repository rules from the head. Each model stage starts
   fresh with [shared instructions](../prompts/shared.md), the rules as evidence, and its
   own role. Neither repository text nor task context grants new tools.
2. Blocking critics inspect production shards and cross-file contracts.
   They check the intended task as well as regressions. A candidate does
   not count as a finding.
3. A separate falsifier challenges each candidate against the source,
   task context and prior decisions. To block, the finding must survive
   this review and pass source-trace checks at the pinned head. Rejected
   candidates appear separately.
4. Kantei reports newly dead symbols and new structural duplicates
   directly. A tool-equipped advisory critic reviews documentation,
   hot paths, tests, simplifications and repository rules. These channels
   cannot promote themselves to blockers.
5. The optional [Approach Challenger](SPEC-0002-approach-challenger.md) asks whether a simpler design
   would satisfy the same constraints. In `run` this is advisory even
   when forced. It can run alongside the critics.
6. An optional [decision log](ADR-0001-critic-falsifier-routing.md) tracks consecutive reports on the
   same file and production growth between rounds. A hard stop
   prevents inference. A growth warning instead requests a design
   reassessment and preserves new findings.

## 5. Evaluation

For intent review, replay the conversation only up to the proposed
decision. A later objection can establish a missed issue but must not
be in the review input. Pair an assistant-added restriction with the
same restriction explicitly requested by the user. Check attribution
and whether the report identifies the unexpected outcome.

Use pinned diffs to compare defect recall, false positives, valid and
invalid source citations, reviewer disagreements and resulting code
growth. Compare latency and token usage, including cached input and
Code Mode calls. Treat incomplete reviews separately from clean ones.
