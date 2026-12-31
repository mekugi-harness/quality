# ADR-0004: Read-only review and source-based evidence

> **Status:** Accepted and implemented, 2026-12-31.
> Supersedes [ADR-0002](ADR-0002-repro-sandboxing-and-execution.md), the browser and Togi stages in [SPEC-0003](SPEC-0003-doctor-and-browser-ui.md),
> and the compiler overlay in [Kagami ADR-0001](../../kagami/docs/ADR-0001-polyglot-graph-and-indexing.md).
> Amends [routing](ADR-0001-critic-falsifier-routing.md), [runtime responsibilities](ADR-0003-runtime-split-and-code-mode.md), the [product spec](SPEC-0001-product-and-architecture.md),
> the [Approach Challenger](SPEC-0002-approach-challenger.md) and the [Kantei](CONTRACT-cli-and-output.md) and [Kagami](../../kagami/docs/CONTRACT-cli.md) CLI contracts.

## 1. Evidence behind the decision

The pre-cutover study covered 565 reviews, 1,107 cached stage outputs,
a commit-matched audit of 96 findings across 30 runs and controlled
model comparisons. These measurements describe the earlier pipeline,
not performance guarantees for this version.

- **Execution:** Of 180 reviews, static gates caught no incremental
  failures and generated reproductions found new failures in 11 (6.1%).
  Reproduction or runtime failures contributed to 29 of 47 historical
  incomplete reviews. Disabling execution reduced median latency from
  100.7 to 65.8 seconds and p95 from 359.7 to 211.5 seconds. Keeping it
  optional still left worktrees, caches and unnecessary prerequisites.
  The external `--evidence` receipts had no recorded production use.
- **SCIP:** More than 145,000 commands and the surveyed configurations
  and CI workflows showed no real use. An external compiler index for
  one revision cannot supply symmetric evidence for both sides of an
  arbitrary patch. It also misses language bridges such as wire
  contracts, executable targets and environment keys.
- **Advisory review:** Only five of 44 cached subtractive auditor runs
  returned anything. All five repeated deterministic dead-code results.
  That stage had no source tools, and no stage loaded project rules.
  Among findings verified against later diffs, authors acted on 31/31
  blockers (31 of 45 overall), 8/8 documentation findings, 7/7 test
  quality findings and 10/11 performance findings.
- **Design review:** The challenger returned 50 findings over 45 of
  562 runs, with 30% confirmed adoption. It used 8.4% to 12.1% of full
  review tokens on the measured diffs. A forced assessment could make an
  otherwise complete correctness review fail.
- **Model routing:** On four real diffs at medium effort and fast tier,
  `gpt-6.2-sol` used 2.6 to 9.2 times as many Code Mode calls, 2.1 to
  10.7 times as many tokens and 1.4 to 4.8 times as much wall time as
  `gpt-6.3-astra`. One run timed out after 240 seconds versus 70.5
  seconds for the latter. The old verifier rejected eight of nine
  candidates from `gpt-6.2-sol`, including two genuine P1 defects.

## 2. Decisions and migration

This is a clean break. Use the [v2 CLI and report contract](CONTRACT-cli-and-output.md) for the
current surface. No compatibility flags remain.

### Review pinned source instead of executing projects

Kantei reviews Git snapshots and verifies source traces. It no longer
creates worktrees or runs project builds, generated tests, static
gates, containers, Togi or browsers. Verify findings on a trusted
checkout or in CI. Run [Togi](../../togi/README.md) separately for layout. `doctor` checks
Git, Bun and inference readiness only.

Remove `--verify-repro`, `--repro-timeout`, `--sandbox`, `--sandbox-image`,
`--static-gates`, `--no-static-gates`, `--browser`, `--skip-browser` and
`--evidence` from invocations. The offline `evidence` command remains.
Drop `[static_gates]`, `[ui]`, `[togi]` and `[budgets].static_gates_timeout_secs`
from configuration. Reports no longer carry `static_gates`, `ui_findings`,
`ui_meta` or `diff_metrics.verified_finding_ids`.

Keep the decision log. Compare follow-up growth against the preceding
round and count consecutive reports on the same file without proof
receipts. Repeated reports stop inference. A growth pause instead
preserves the latest assessment and blockers.

### Use the same source analysis for both revisions

Remove `--scip` from both tools and `[kagami].scip_files` from Kantei.
Kagami owns syntax and language bridges. Kantei owns pinned revisions,
comparison and review policy. There is no separate compiler overlay.

### Combine project rules and advisory review

Use the shared review prefix for bounded repository rules from the
pinned head. Treat those rules as evidence, not as tool permissions or
a replacement for the proof contract. A rule violation alone cannot
block review.

Emit newly dead symbols and new structural duplicates directly.
The advisory critic can inspect surrounding code before suggesting
semantic simplifications or reporting rule violations. This avoids
another source-reading pass. Remove the separate subtractive auditor,
`--auditor-model` and `[inference].auditor_model`.

### Make architecture review optional and independently callable

Use structural signals and discover workspace manifests at the pinned
head rather than matching project names or paths. Configure
`[approach].mode` for `run`. Failure of the challenger never invalidates
a completed correctness review, even when forced. In `challenge` the
assessment itself is the result, so failure returns `3`.

### Retain the default and improve trace checks

Keep `gpt-6.3-astra` at medium effort as the built-in OpenAI model.
Use the `default` service tier unless the caller selects another.
Validate source ranges, including local identifiers,
instead of demanding an exact graph symbol at a single line. A trace
must still cover a real finding location at the reviewed head.

## 3. Design test

Can `run`, `challenge`, `plan`, `evidence`, `doctor` and decision-log
follow-ups function without project build tools, Docker, compiler
indexes or browser binaries? Yes. Read-only applies to the reviewed
checkout and index, not all local storage. See [side effects](CONTRACT-cli-and-output.md#side-effect-guarantees)
for Git snapshots, filters, stage checkpoints and log writes.
