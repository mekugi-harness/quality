# SPEC-0001: Product & Architecture

> **Status:** Accepted target architecture (amended by [ADR-0004](ADR-0004-read-only-review-cutover.md); clean-break cutover not yet shipped in runtime code)

## 1. Intent & Problem Statement

Adversarial LLM code review frequently degrades codebases over 1-3 rounds by introducing defensive bloat:

1. **Asymmetric incentives:** A prompted reviewer is rewarded for producing findings and pays no penalty for increased complexity or maintenance burden.
2. **Unverified hypotheticals:** Without caller context or trace verification, reviewers flag failure modes that are impossible under existing module invariants.
3. **One-way additive ratchet:** Fix passes add guards, abstractions, and fallback paths, while no stage checks whether newly added code violates repository rules or duplicates existing helpers.
4. **Multi-round spirals & self-contradiction:** Empirical audit of 616 review findings showed that over 75% of bloat-risk findings clustered in multi-round parser/heuristic whack-a-mole PRs, compounded by zero memory of prior-round trade-offs and blindness to stacked-PR boundaries.

\`kantei\` is a pure read-only, zero-side-effect Git diff reviewer whose goal is high defect precision with near-zero defensive bloat.

## 2. Scope, Non-Goals & Boundary with \`kagami\` and \`togi\`

### In Scope
- Reviewing Git diff ranges (\`base..head\`), staged snapshots, working-tree snapshots, and unified patches with fresh, isolated, read-only per-stage contexts.
- Embedding \`kagami\` in memory on pinned Git revisions for caller/callee tracing, cross-language bridges (\`WireContract\`, \`ExecTarget\`, \`EnvKey\`), newly dead symbols, newly duplicated functions, and broken documentation links.
- Automatically loading repository project instructions (\`AGENTS.md\` / \`CLAUDE.md\` at \`head_sha\`) into the shared review prefix so all LLM stages enforce repository engineering rules and conventions.
- Prioritizing high-ROI defect classes: cross-file/cross-language contracts, security boundaries, and concurrency/lifecycle races.
- Gating blocking findings on source-verified reachability traces corroborated against the pinned revision and Kagami graph.
- Surfacing deterministic bloat evidence (0 tokens) alongside a tool-equipped Unified Advisory Critic covering docs/wording, hot-path performance, test quality, semantic bloat, and project-rule violations.
- Providing an architectural Approach Challenger (auto-gated in \`kantei run\` and standalone via \`kantei challenge\`).
- Persisting round-to-round review decisions (\`--decision-log\`) to prevent multi-push self-contradiction and detect unverified fix-loop growth.
- Producing machine-readable JSON reports and human-readable Markdown summaries.

### Non-Goals
- **Executing project builds, tests, static gates, or browsers:** Compilation, test suites, linters, reproduction execution, \`togi\` UI builds, and browser checks belong to developers, coding agents, \`togi\`, and CI on their own warm workspaces (see [ADR-0004](ADR-0004-read-only-review-cutover.md)). \`kantei\` never creates worktrees, invokes Docker, launches Playwright, or runs repository shell commands.
- **External compiler indexes (SCIP):** Both \`kantei\` and \`kagami\` operate strictly on pure tree-sitter graphs and cross-language bridges with zero compiler-index dependency.
- **Living inside \`kagami\`:** \`kagami\`, \`kantei\`, and \`togi\` remain separate composable tools in one workspace. \`kantei\` embeds \`kagami\` with \`default-features = false\` and reads pinned Git objects in memory with zero disk side effects.
- **Tight coupling to a single agent loop:** \`kantei\` runs standalone via CLI so it stays free of coder session bias and can be evaluated independently.
- **Unbounded autonomous fix loops or auto-merging:** \`kantei\` emits verdicts and evidence; fix loops and merge authority remain external.

## 3. Primary User Journeys

1. **Coding-agent post-implementation review:** A coding agent finishes a patch, runs \`kantei run --base <ref> --head HEAD\` (or \`--patch -\` / \`--working-tree\`), fixes trace-backed blocking findings (verifying on its own warm checkout), and acts on high-signal advisory/rule findings.
2. **Fast architectural check (\`kantei challenge\`):** Before polishing line-level details on a large or structural change, a developer or agent runs \`kantei challenge\` to evaluate abstraction boundaries and simpler alternatives at ~8-15% of a full review's token cost.
3. **Offline inspection (\`kantei plan\` and \`kantei evidence\`):** Inspect sharding coverage, newly dead symbols, newly duplicated functions, broken doc links, and cross-language boundary maps without credentials or inference calls.
4. **Local pre-PR check / CI review gate:** Run \`kantei run\` against \`main..HEAD\` (or a PR diff) with zero Docker, Chromium, or build-toolchain host requirements.

## 4. Pipeline Architecture & Rationale

Each stage runs in a fresh, strictly read-only context with a narrow, counter-balanced mandate:

1. **Boundary-Aware Context & Project Instructions Assembly (Deterministic, 0 Tokens)**
   - Indexes pinned Git refs (\`head_sha\`, and \`base_sha\` as needed) in memory via embedded \`kagami\`. Identifies callers, callees, cross-language bridges, newly dead code (in changed and unchanged files), origin-attributed similar functions, and new document/interface issues.
   - Loads repository project instructions (\`AGENTS.md\` / \`CLAUDE.md\` from repo root and changed-path ancestor directories at \`head_sha\`, deduplicated and capped per \`[instructions]\`) into the shared review prefix as repository engineering rules (evidence, never overriding harness safety or schemas).
   - Attaches explicit task intent (\`--pr-context\`) and persisted prior-round decision memory (\`--decision-log\`).

2. **Scoped Blocking Critics (Shard + Cross-Boundary, Read-Only Code Mode)**
   - For new features, checks whether a user or agent can discover the capability, complete the intended task, tell what happened, and recover from ordinary errors.
   - Runs prioritized passes for **cross-file contracts**, **security boundaries**, **concurrency/lifecycle**, and **CI/build/config** before a capped local control-flow pass.
   - \`0 findings\` is the explicit default outcome.

3. **Skeptical Falsifier & Source-Trace Proof Gate (Read-Only Code Mode)**
   - A fresh, per-candidate stage attempts to **disprove** each candidate blocking finding against caller invariants, \`--pr-context\` scope/non-goals, project rules, and \`--decision-log\` prior decisions.
   - Surviving blocking findings must carry a concrete \`reachability_trace\` (\`entry_point -> call_path -> failing_state\`) corroborated against pinned \`head_sha\` files and the Kagami graph. Findings may optionally include a concise non-executed repro sketch for the caller to run locally.
   - Rejected candidates are recorded under \`rejected_findings\`.

4. **Deterministic Bloat Evidence + Unified Advisory Critic (Read-Only Code Mode)**
   - Deterministic \`kagami dead\`, \`kagami unchanged_dead\`, and newly introduced \`kagami similar\` matches enter the report directly at 0 tokens.
   - A single Code Mode-equipped Advisory Critic evaluates non-blocking channels: \`doc_and_wording_findings\`, \`perf_findings\`, \`test_quality_findings\`, and semantic \`bloat_candidates\` (redundant validation, speculative abstractions, defensive wrappers, duplicate helpers, and concrete repository-rule violations grounded in loaded project instructions).
   - Because the Advisory Critic has read-only Code Mode tools, it verifies existing helpers and module invariants before recommending deletion or reuse.

5. **Approach Challenger (Auto-Gated in \`kantei run\`, Standalone in \`kantei challenge\`)**
   - Zooms out from line diffs to evaluate problem/solution proportionality and abstraction boundaries (see [SPEC-0002](SPEC-0002-approach-challenger.md)). Always advisory in \`kantei run\`.

6. **Anti-Ping-Pong Decision Log & Growth Guard**
   - Tracks round-to-round findings, accepted trade-offs, and net production LoC delta across fixed-base follow-up rounds without requiring Kantei-executed tests or external proof receipts.
   - Repeated reports on the same file across three consecutive rounds trigger \`circuit_breaker\`; significant net production expansion on a follow-up round triggers \`redesign_required\` with an Approach/simplification assessment.

## 5. Calibration & Evaluation Strategy

Evaluate harness and prompt changes on pinned historical diffs tracking:
- **Defect recall** on known-buggy diffs.
- **Blocking & advisory precision** (acted-on rate vs false positives across clean and stacked diffs).
- **Trace corroboration accuracy** (minimizing both unverified hallucinations and citation-parser false rejections).
- **Latency and token efficiency** (including Code Mode turn counts and KV cache hit rate across stages).
