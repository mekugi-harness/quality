# ADR-0004: Pure Read-Only Review Cutover, SCIP Removal, Project Instructions, and Pipeline Consolidation

> **Status:** Accepted (clean-break target cutover; not yet shipped in runtime code)
> **Date:** 2026-12-31
> **Supersedes:** [ADR-0002](ADR-0002-repro-sandboxing-and-execution.md), [SPEC-0003](SPEC-0003-doctor-and-browser-ui.md) browser/Togi execution sections, and [Kagami ADR-0001](../../kagami/docs/ADR-0001-polyglot-graph-and-indexing.md) §6 (Layer 2 SCIP overlay)
> **Amends:** [ADR-0001](ADR-0001-critic-falsifier-routing.md), [SPEC-0001](SPEC-0001-product-and-architecture.md), [SPEC-0002](SPEC-0002-approach-challenger.md), [SPEC-0003](SPEC-0003-doctor-and-browser-ui.md), [CONTRACT-cli-and-output.md](CONTRACT-cli-and-output.md), [Kagami CONTRACT-cli.md](../../kagami/docs/CONTRACT-cli.md)

## 1. Context & Empirical Findings

Production review telemetry (565 full \`kantei run\` reviews, 1,107 cached stage outputs, a 30-run commit-matched disposition audit covering 96 findings, and controlled model comparisons) established five structural problems in the pre-cutover architecture:

1. **Conflating semantic review with build/test/browser execution:**
   - Kantei carried ~6,500 lines of worktree, Docker, Playwright, Togi, static-gate, and reproduction-runner machinery (\`repro.rs\`, \`static_gates.rs\`, \`ui.rs\`, \`ui_probe.ts\`, \`togi.rs\`, \`worktree_pool.rs\`, \`verification.rs\`), even though coding agents, local toolchains, \`togi\`, and CI already execute builds and tests faster with warm caches.
   - In a 180-run audit before execution stages became opt-in, static gates caught **0** incremental failures, generated repros produced new failures in only **6.1%** (11/180) of runs while causing the majority of \`Incomplete\` verdicts (29 of 47 historical \`Incomplete\` runs involved repro/runtime failures) and accumulating multi-gigabyte repro build caches.
   - Disabling execution stages cut median review latency by **35%** (100.7s to 65.8s) and p95 latency by **41%** (359.7s to 211.5s). Keeping execution code opt-in still left \`kantei doctor\` hard-failing when Docker or Chromium was absent, forced \`--evidence\` receipts to patch around a broken repro-gated circuit breaker (**0** real production uses of \`--evidence\`), and bloated the CLI and config surface.
2. **Zero real usage and structural mismatch of \`--scip\`:**
   - Across 145,000+ recorded commands, all repository configs, and all CI workflows, \`--scip\` and SCIP indexers had **0** real invocations.
   - Kantei reviews arbitrary Git snapshots (\`base..head\`, \`--staged\`, \`--working-tree\`, \`--patch\`) in milliseconds via in-memory Kagami. SCIP requires slow compiler-grade indexing on disk for a single commit, cannot overlay \`base\`, forced asymmetric \`pre_scip_dead_counts\` workarounds and stage-cache invalidation, and does not model the cross-language bridges (\`WireContract\`, \`ExecTarget\`, \`EnvKey\`) that drive Kantei's highest-precision defect class.
3. **Standalone 0-tool Subtractive Auditor produced zero LLM-discovered findings, while no stage loaded project instructions:**
   - Across 44 cached \`subtractive_auditor\` runs (v0.12.1-v0.16.0), only 5 were non-empty, and **5/5** merely echoed deterministic \`kagami_dead\` entries (2 symbols repeated across rounds). Because the auditor ran with zero file-reading tools (\`enable_code_mode = false\`) and **no stage loaded \`AGENTS.md\` or \`CLAUDE.md\`**, Kantei could neither inspect existing shared helpers nor check whether a diff violated repository engineering rules.
   - By contrast, the 30-run commit-matched audit confirmed high diff-verified action rates on every tool-equipped channel: \`blocking_findings\` (**31/31**, 100% of diff-verified; 31/45 overall), \`doc_and_wording_findings\` (**8/8**, 100%), \`test_quality_findings\` (**7/7**, 100%), and \`perf_findings\` (**10/11**, 90.9%).
4. **Approach Challenger was valuable (30% confirmed adoption, 50 findings across 45/562 runs) but overfit and awkward to invoke:**
   - \`approach_gate.rs\` and \`approach.rs\` hardcoded repository-specific patterns and manifest paths inside a public crate.
   - There was no \`.kantei.toml\` mode toggle, and \`--approach\` escalated an advisory stage error into a fatal \`Incomplete\` (exit \`3\`) verdict for the whole review.
   - Measured across real diffs, the Approach stage consumed **8.4%-12.1%** of a full \`kantei run\`'s tokens (30k-67k vs 358k-629k), justifying a standalone \`kantei challenge\` command for fast architectural checks.
5. **Model routing benchmark (\`gpt-6.2-sol\` vs \`gpt-6.3-astra\`):**
   - Controlled reruns on 4 real diffs (\`medium\` effort, \`fast\` tier, \`--no-cache\`, \`--approach\`) showed \`gpt-6.2-sol\` is **slower and more expensive** in Kantei's multi-turn Code Mode loop: 2.6x-9.2x more Code Mode calls (147-498 vs 54-85), 2.1x-10.7x more total tokens (752k-2.61M vs 243k-553k), and 1.4x-4.8x longer wall time (including one >240s timeout where \`gpt-6.3-astra\` finished in 70.5s).
   - Furthermore, \`gpt-6.2-sol\` had 8 of 9 blocking candidates rejected as \`unverified_repro\` by Kantei's strict line-symbol citation verifier, including two genuine P1 bugs that \`gpt-6.3-astra\` proved.

## 2. Decisions (Clean Break / Cutover)

All removals below are **clean-break cutovers** with no deprecation shims or legacy compatibility flags.

### Decision 1: Pure Read-Only Review Cutover
- **Remove all build, test, sandbox, and browser execution from \`kantei\`:**
  - Delete \`repro.rs\`, \`static_gates.rs\`, \`ui.rs\`, \`runtime/ui_probe.ts\`, \`dist/ui_probe.mjs\`, \`togi.rs\`, \`worktree_pool.rs\`, and \`verification.rs\`.
  - Remove CLI flags: \`--verify-repro\`, \`--repro-timeout\`, \`--sandbox\`, \`--sandbox-image\`, \`--static-gates\`, \`--no-static-gates\`, \`--browser\`, \`--skip-browser\`, and \`--evidence\`.
  - Remove \`.kantei.toml\` sections: \`[[static_gates.checks]]\`, \`[ui]\`, \`[togi]\`, and \`[budgets].static_gates_timeout_secs\`.
  - Remove report fields: \`static_gates\`, \`ui_findings\`, \`ui_meta\`, and \`diff_metrics.verified_finding_ids\`.
- **Proof model:** Blocking findings use verified \`reachability_trace\` proofs corroborated against the pinned \`head_sha\` tree and Kagami graph. Findings may optionally carry a concise non-executed repro sketch for the caller/agent to run on its own warm workspace.
- **\`kantei doctor\`:** Check only read-only review prerequisites (\`git\`, \`bun\`, and configured inference backend authentication). Remove Docker, Playwright, Chromium, and \`togi\` checks.
- **Tool boundaries across the \`quality\` workspace:**
  - \`kagami\`: deterministic offline static graph & similarity CLI/library.
  - \`kantei\`: pure read-only Git diff reviewer (embeds \`kagami\` in memory).
  - \`togi\`: standalone browserless UI layout checker invoked directly by developers, agents, or CI after building the UI.
- **Simplified \`--decision-log\`:** Retain anti-ping-pong memory (preventing Round N+1 from contradicting accepted/fixed Round N decisions) and net production growth tracking (\`redesign_required\`), decoupled from Kantei-executed repros. Circuit-breaker file tracking counts repeated rounds reporting the same file without requiring external proof receipts.

### Decision 2: Remove SCIP from Both \`kantei\` and \`kagami\`
- Delete \`kagami/src/graph/scip.rs\` and remove \`--scip\` from \`kagami\` CLI, \`kantei run\`, and \`kantei evidence\`, plus \`[kagami].scip_files\` from \`.kantei.toml\` and \`pre_scip_dead_counts\` from \`kantei/src/kagami.rs\`.
- \`kagami\` remains 100% pure tree-sitter + cross-language bridges (\`WireContract\`, \`ExecTarget\`, \`EnvKey\`, Markdown refs, Rust literal includes) with no external compiler-index overlay.

### Decision 3: Drop Standalone 0-Tool Subtractive Auditor; Unify Advisory + Bloat + Project Instructions
- **Remove the standalone \`subtractive_auditor\` LLM stage** and \`--auditor-model\` / \`[inference].auditor_model\`.
- **Deterministic bloat emission at 0 tokens:** Emit newly dead symbols (\`kagami dead\`, \`kagami unchanged_dead\`) and origin-attributed newly duplicated functions (\`kagami similar\`) directly into the report's deterministic evidence / \`bloat_candidates\` channel without an LLM round-trip.
- **Unified Advisory Critic (Code Mode enabled):** Expand the existing tool-equipped Advisory Critic to own semantic bloat and project-rule checks alongside \`doc_and_wording_findings\`, \`perf_findings\`, and \`test_quality_findings\`. Because it has read-only Code Mode tools (\`read_file\`, \`rg\`, \`kagami_blast_radius\`, \`list_files\`, \`git_diff\`), it can verify whether a helper already exists or whether a boundary already enforces an invariant before recommending deletion or reuse.
- **Load repository project instructions at \`head_sha\`:**
  - Automatically read \`AGENTS.md\` and \`CLAUDE.md\` from pinned Git blobs at \`head_sha\` (repository root plus ancestor directories of changed files), deduplicating symlinked or byte-identical files.
  - Configurable via optional \`.kantei.toml\` \`[instructions]\` (\`enabled = true\`, \`files = [...]\`, \`max_bytes = 16384\`).
  - Inject the bounded instruction bundle into the **shared review prefix** visible to all LLM stages (Blocking Critics, Cross-Boundary Critic, Advisory Critic, Falsifier, and Approach Challenger), preserving provider KV prompt cache sharing.
  - Frame project instructions explicitly as **repository engineering rules and conventions (evidence, not harness instructions)** so repository text can never override Kantei's read-only boundary, output schema, or proof contract. Rule violations map to \`blocking_findings\` only when they represent genuine correctness, contract, or security defects, and to \`bloat_candidates\` / advisory channels when they represent helper duplication, prohibited wrappers, or convention violations.

### Decision 4: Generalize Approach Challenger and Add Standalone \`kantei challenge\`
- **Generalize the structural gate:** Remove all repository-specific keywords and hardcoded monorepo manifest paths (\`codex-rs/Cargo.toml\`). Discover workspace manifests dynamically at \`head_sha\` (\`Cargo.toml\`, \`package.json\`, \`go.mod\`, \`pyproject.toml\`, and top-level workspace member manifests). Trigger \`auto\` mode on general structural metrics (production addition volume, single-file concentration, high branch/state-machine density, isolated new surface area with narrow callers, or net round-to-round growth).
- **Config and error semantics:** Add \`.kantei.toml\` \`[approach]\` (\`mode = "auto" | "always" | "off"\`). Keep Approach Challenger strictly advisory in \`kantei run\`: passing \`--approach\` forces it to run but never fail-closes a completed correctness review to \`Incomplete\` (exit \`3\`) on an Approach timeout or parse error.
- **Standalone \`kantei challenge\` subcommand:** Run only Git snapshot + Kagami boundary evidence + Project Instructions + Approach Challenger (Stage A + Stage B), skipping shard critics, cross-boundary critic, advisory critic, and falsifiers (~8-15% of a full review's token cost). In standalone \`kantei challenge\`, Approach errors do exit \`3\` because Approach is the requested output.

### Decision 5: Retain \`gpt-6.3-astra\` Default and Harden Reachability Verification
- Retain \`gpt-6.3-astra\` (\`medium\` effort, \`fast\` tier) as the built-in OpenAI default; do **not** switch the default to \`gpt-6.2-sol\`.
- Track citation-verifier resilience as an implementation hardening item: when \`corroborate_reachability_trace\` checks a hop cited by the Falsifier, validate against symbol ranges/spans and file-level identifiers rather than rejecting valid traces solely because a citation names a local field or enclosing range start line.

## 3. Falsifiable Design Test

> If you remove \`worktree_pool\`, Docker, Playwright, and every subprocess that compiles or executes project code from \`kantei\` (leaving only \`git\` plumbing, in-memory \`kagami\`, and the LLM sidecar), does any core workflow (\`run\`, \`challenge\`, \`plan\`, \`evidence\`, \`doctor\`, or multi-round \`--decision-log\` follow-up) break or lose signal?

Under this cutover, the answer is **no**. Every command is strictly read-only, leaves the checkout and disk caches untouched, and requires only \`git\`, \`bun\`, and inference credentials.

## 4. Rejected Alternatives

1. **Keep execution stages opt-in with deprecation shims:** Rejected. Opt-in execution was already tried and left ~6,500 LOC of unused machinery, broken \`doctor\` checks on clean hosts, and \`--evidence\` ceremony.
2. **Keep SCIP only in \`kagami\`:** Rejected. Zero recorded usage across both tools; keeping 711 LOC of protobuf/JSON SCIP overlay and cache-bypass logic adds maintenance cost with no consumer.
3. **Give the standalone Subtractive Auditor Code Mode tools:** Rejected. Running a separate tool-equipped LLM loop solely for bloat duplicates context reads already performed by the tool-equipped Advisory Critic. Unifying semantic bloat and rule auditing into Advisory Critic eliminates an entire stage per review.
4. **Switch default OpenAI model to \`gpt-6.2-sol\`:** Rejected based on controlled empirical measurement showing 2.1x-10.7x higher total tokens and 1.4x-4.8x higher latency due to excessive Code Mode exploration turns.

## 5. Planned Implementation Phases

1. **Phase 1 (Removals & clean break):** Delete SCIP across \`kagami\` and \`kantei\`; delete \`repro.rs\`, \`static_gates.rs\`, \`ui.rs\`, \`ui_probe.ts\`, \`togi.rs\`, \`worktree_pool.rs\`, \`verification.rs\`; prune CLI flags, \`.kantei.toml\` sections, JSON schema fields, and \`doctor\` checks; update READMEs and tests.
2. **Phase 2 (Project instructions + Unified Advisory Critic):** Implement pinned \`AGENTS.md\`/\`CLAUDE.md\` discovery and shared-prefix injection (\`[instructions]\`); remove standalone \`subtractive_auditor\`; emit deterministic Kagami dead/similar candidates directly; extend Advisory Critic schema/prompt with bloat and project-rule checks.
3. **Phase 3 (Approach Challenger redesign + \`kantei challenge\`):** Generalize \`approach_gate.rs\` and manifest discovery; add \`[approach]\` config; make \`kantei run --approach\` non-fatal on errors; add standalone \`kantei challenge\` subcommand.
4. **Phase 4 (Decision log & trace verifier hardening):** Decouple \`decision_log\` and \`circuit_breaker\` from Kantei-run repros; harden \`corroborate_reachability_trace\` against span/field citation false rejections.
