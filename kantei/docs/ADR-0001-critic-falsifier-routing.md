# ADR-0001: Critic, Falsifier, and Subtractive Auditor Model Routing & Independence

> **Status:** Accepted (amended by [ADR-0004](ADR-0004-read-only-review-cutover.md); clean-break cutover pending implementation)
> **Date:** 2026-11-27 (amended 2026-12-31)
> **Context:** [SPEC-0001](SPEC-0001-product-and-architecture.md), [CLI contract](CONTRACT-cli-and-output.md),
> [Mekugi Devin findings](INVESTIGATION-mekugi-devin-findings.md) and blind review safeguards.

## 1. Context & Problem

Empirical auditing of 616 Devin inline review threads across 52 `mekugi` PRs showed that single-stage adversarial review suffers from three structural failure modes:

1. **Correlated blind spots and rubber-stamping:** When the same model and session both proposes a defect and evaluates whether it is worth blocking on, it rationalizes speculative edge cases rather than disproving them (e.g., `local_control_flow` produced 33.3% noise/bloat and `speculative_assumption` produced 100% noise).
2. **Multi-push self-contradiction:** Stateless reviewers with zero memory of prior rounds repeatedly flagged the side effects of their own previous-round fixes (observed in `mekugi` PRs `#31`, `#37`, `#54`, `#58`, and `#82`).
3. **Host runtime differences:** Not every provider CLI is installed
   on every host. Route stages through provider adapters that use
   direct APIs or configured CLI wrappers.

This ADR defines how the **Scoped Critic**, **Skeptical Falsifier**, and **Subtractive Auditor** are routed, isolated, budgeted, and calibrated so that precision stays high while defensive bloat stays near zero.

## 2. Decision: Cross-Model Routing & Fresh-Context Independence

### 2.1 Heterogeneous Model Family Separation (Default)

- **Critic and Falsifier MUST use different model families by default** whenever credentials for at least two providers are configured (for example, an OpenAI reasoning model as Critic and an Anthropic Claude model as Falsifier, or the inverse).
- **Rationale:** Cross-family routing breaks correlated hallucination modes (e.g., identical misreadings of Rust borrow/lifetime boundaries or shell-quoting edge cases) and prevents stylistic self-agreement during falsification.

### 2.2 Same-Family Degraded Mode (Explicit Fallback)

- When only one provider is configured, `kantei` MAY run Critic and Falsifier on the same model family **only if**:
  1. Every stage executes in a **fresh, zero-history context** (no shared thread, system prompt, or scratchpad).
  2. The Falsifier receives an inverted adversarial framing (*"assume the candidate finding is a false positive and attempt to disprove it"*).
  3. Output metadata records `routing.independence = "same_family_degraded"` so offline calibration never pools degraded runs with cross-family runs.

### 2.3 Unified Advisory & Bloat Critic (Amended by ADR-0004)

- The former standalone 0-tool **Subtractive Auditor** is removed: across 44 cached runs it produced 0 LLM-originated bloat findings (only echoing deterministic `kagami_dead`), and without file-reading tools or project instructions it could not verify existing helpers or repository rules.
- Deterministic `kagami dead`, `kagami unchanged_dead`, and newly introduced `kagami similar` candidates emit directly at 0 tokens.
- Semantic bloat auditing (`redundant_validation`, `speculative_abstraction`, `defensive_wrapper`, `duplicate_helper`, and concrete project-rule violations) is unified into the **Code Mode-equipped Advisory Critic** alongside `doc_and_wording_findings`, `perf_findings`, and `test_quality_findings`.

### 2.4 Read-Only Capability Boundary

Keep judge inputs separate from the critic:

- **All LLM stages** (Blocking Critics, Cross-Boundary Critic, Unified Advisory Critic, Falsifier, and Approach Challenger) run with **zero shell, write, web-search, or delegation tools**. They receive bounded read-only Code Mode tools over pinned Git objects and in-memory `kagami` graphs, plus bounded repository project instructions (`AGENTS.md` / `CLAUDE.md` from `head_sha`) in the shared prefix.
- **Falsifier** emits either a structured rejection or a source-verified `reachability_trace` proof (optionally with a concise non-executed repro sketch for the caller to run on its own workspace). `kantei` never executes project tests or builds (see [ADR-0004](ADR-0004-read-only-review-cutover.md)).

## 3. Context Partitioning & Information Asymmetry

Scoped Critics inspect the `base..head` diff, bounded source reads and
`kagami` evidence (callers, callees and cross-language bridges). Only
the blocking critics also get a bounded excerpt of `--pr-context`.
It tells them what a new feature should accomplish, not whether it works.
The Falsifier checks each candidate against the full scope and prior
decisions.

| Stage | Inputs Visible | Explicitly Blinded To | Mandate |
| --- | --- | --- | --- |
| **Scoped & Cross-Boundary Critics** | Diff, Kagami boundary map, `AGENTS.md`/`CLAUDE.md`, `--pr-context` task excerpt | Prior decisions, peer drafts | Surface P0/P1 blocking candidates |
| **Skeptical Falsifier** | `base..head` diff, Kagami graph, `AGENTS.md`/`CLAUDE.md`, full `--pr-context`, `--decision-log`, **one candidate finding at a time** | Critic chain-of-thought, Critic model identity, sibling candidates | Disprove the candidate first; if it survives, produce a corroborated `reachability_trace` |
| **Unified Advisory Critic** | Diff, Kagami dead/similar/doc evidence, `AGENTS.md`/`CLAUDE.md`, Code Mode tools | Critic candidates, Falsifier verdicts | Emit non-blocking `doc_and_wording_findings`, `perf_findings`, `test_quality_findings`, and semantic `bloat_candidates` / rule violations |

### Key Asymmetry Rules

1. **Per-finding Falsifier isolation:** The Falsifier evaluates **one candidate finding per fresh invocation** (parallelizable up to a concurrency cap). Batching all findings into one prompt causes cross-finding anchoring and rubber-stamping.
2. **Channel-ordered Critic execution:** The Critic executes high-ROI passes first (`cross_file_contract`, `security`, `concurrency_lifecycle`), followed by strictly proof-taxed `local_control_flow` and `ci_build_or_config`. `doc_and_wording` runs in a separate non-blocking channel so wording nits never share a prompt budget or severity scale with blocking bugs.

## 4. Stage-Specific Proof Tax, Budgets & Runaway Guards

### 4.1 Proof Tax by Channel

These channel rules apply to `--verify-repro auto`. The default
review requires a source trace instead of executing tests.
The table reflects the 616-thread `mekugi` signal-to-noise audit:

| Channel | Empirical Signal (`mekugi`) | Required Proof to Enter `blocking_findings` | Per-File Candidate Cap (per Round) |
| --- | --- | --- | --- |
| `cross_file_contract` | 69.8% bug / 6.4% noise | `repro_test` preferred; `reachability_trace` allowed for cross-runtime wire/RPC boundaries | Uncapped (bounded by stage budget) |
| `security` | 69.2% bug / 0.0% FP | `repro_test` required for parser/guard/path bugs; `reachability_trace` allowed for TOCTOU/CI/supply-chain | Uncapped |
| `concurrency_lifecycle` | 58.6% bug / 19.0% noise | `repro_test` (e.g., `go test -race`, barrier test) preferred; `reachability_trace` allowed for non-deterministic OS/PTY/signal races | 5 |
| `ci_build_or_config` | 37.8% bug / 13.5% noise | Deterministic config/schema failure or concrete workflow `reachability_trace` | 5 |
| `local_control_flow` | 31.9% bug / 33.3% noise | **`repro_test` mandatory** (no trace fallback except explicitly justified OS/hardware-only paths) | **3** (prevents PR `#31`/`#80` whack-a-mole spirals) |
| `doc_and_wording` | 4.4% bug / 34.1% noise | Non-blocking channel only; never promoted to `blocking_findings` | 10 |

### 4.2 Token, Turn, and Runaway Budgets

Bound turns, total tokens and repeated errors. Compare normalized error
signatures to detect repetition:

| Stage | `max_turns` | `max_total_tokens` (default) | `repeated_error_limit` | Wall-Clock Cap |
| --- | ---: | ---: | ---: | ---: |
| Scoped Critic (all blocking channels combined) | 12 | 120,000 | 3 | 120 s |
| Scoped Critic (`doc_and_wording` channel) | 4 | 30,000 | 2 | 45 s |
| Skeptical Falsifier (per candidate finding) | 8 | 50,000 | 3 | 60 s |
| Subtractive Auditor | 6 | 60,000 | 2 | 60 s |
| **Hard Run-Level Cap** | — | **400,000** | — | **300 s** |

- **Fail-closed on budget exhaustion:** If a blocking stage hits its token, turn, stuck-loop, or wall-clock cap before completing, the run MUST emit `verdict: "incomplete"` (exit code `3`) with partial evidence preserved. Unverified candidates are **never** promoted to `blocking_findings` on timeout or budget exhaustion.
- **Bounded capacity retries:** On transient capacity or 5xx errors,
  try up to three fresh invocations with backoff (5s, 15s) without
  silently substituting models.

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
      "had_repro": false,
      "prod_loc_added": 100,
      "recorded_at": "2026-11-27T00:00:00Z"
    }
  ]
}
```

### Decision-Log Invariants

1. **Correctness outcomes:** `reported` (written by Kantei), `fixed`,
   `accepted_tradeoff`, `intentional_scope`, `dismissed_fp`, `superseded`.
2. **Anti-ping-pong enforcement:** If a Round $N+1$ candidate finding targets the same `file` + `symbol` (or behavioral invariant) and reverses a prior `fixed`, `accepted_tradeoff`, or `intentional_scope` entry, the Falsifier MUST reject it with `rejection_reason: "contradicts_prior_round"` unless `--pr-context` explicitly cites a requirement change superseding `decision_id`.
3. **Circuit-breaker accounting (amended by ADR-0004):** Because `kantei` no longer runs repros or imports external `--evidence` receipts, the circuit breaker tracks repeated review rounds on the same file directly: three consecutive rounds reporting findings on the same file stop the next review before inference (`circuit_breaker`). A clean round resets the streak. Significant net production expansion between follow-up rounds triggers `redesign_required` after review.

## 6. Recommended v0.1 Default Routing Profile & Offline Calibration Plan

### 6.1 Default Routing Profile (Amended by ADR-0004)

- **OpenAI default:** `gpt-6.3-astra` (`medium` effort, `fast` tier) across Critics, Unified Advisory Critic, Falsifier, and Approach Challenger. Controlled benchmarks comparing `gpt-6.2-sol` vs `gpt-6.3-astra` on 4 real diffs showed `gpt-6.2-sol` consumed 2.1x-10.7x more total tokens (2.6x-9.2x more Code Mode calls) and 1.4x-4.8x more wall time while dropping genuine blockers on strict trace citation checks; `gpt-6.3-astra` therefore remains the OpenAI default.
- **Claude default:** `opus` (`high` effort, `default` tier).
- **Explicit overrides:** Configure backend, primary model, and optional falsifier override via `--backend`, `-p/--profile`, `--model`, `--falsifier-model`, `--thinking-effort`, and `--service-tier` (or `.kantei.toml` `[inference]`). `--auditor-model` is removed alongside the standalone Subtractive Auditor.

### 6.2 Offline A/B Calibration Plan (Golden Suite)

Before locking v0.1 defaults or shipping prompt changes, calibrate
offline with pinned SHAs, repeated trials, unbiased `pass@k`/`pass^k`
stability and strict provenance:

- **Golden suite slices (from `mekugi` history):**
  1. *High-signal contract/security/concurrency PRs:* `#40`, `#42`, `#53`, `#78`.
  2. *Bloat-prone parser/heuristic spiral PRs (multi-round replays):* `#31`, `#34`, `#37`, `#54`, `#80`.
  3. *Stacked-PR & intentional-deprecation PRs:* `#43`, `#45`.
  4. *Clean merged PRs:* zero known defects (false-positive control).
- **Routing arms compared:**
  - **Arm A (Baseline):** Same-family Critic + Falsifier (fresh context).
  - **Arm B (Default candidate):** OpenAI Critic + Claude Falsifier.
  - **Arm C (Swapped cross-family):** Claude Critic + OpenAI Falsifier.
- **Promotion thresholds:**
  - $\ge 85\%$ recall on known P0/P1 `cross_file_contract`, `security`, and `concurrency_lifecycle` bugs.
  - $\le 2\%$ blocking false-positive rate across clean + stacked-PR slices.
  - $\ge 90\%$ proof verification rate among promoted `blocking_findings`.
  - **0** self-contradictions across multi-round replays when `--decision-log` is populated.
  - Net production LoC overhead from harness-approved fixes strictly below single-model baseline on spiral PRs.

## 7. Rejected Alternatives

1. **Single-prompt Critic + Self-Check:** Rejected because a single context cannot reliably falsify its own framing; it collapses into polite restatement of the original finding.
2. **3+ Model Debate / Majority-Vote Panel:** Rejected due to 3x–5x token cost, high latency, and well-documented sycophantic convergence toward *"add a defensive check just in case."*
3. **Withholding all intent from the Critic:** A new feature can return
   a plausible but incomplete result without breaking existing callers.
   The Critic needs the intended task to spot that omission. It must
   still check for regressions outside the author's description. Prior
   decisions stay out of the Critic to avoid biasing that search.
4. **Coupling routing to one CLI:** The required command may not be
   on the host's `PATH`. Cross-family routing requires auditable
   per-stage provider adapters.

## 8. Concrete Invariants

1. **Fresh-context isolation:** No stage ever shares conversation history with another stage or with the coding agent that authored the diff.
2. **Per-finding falsification:** Every candidate blocking finding is falsified in its own isolated call, never in a shared batch.
3. **Zero execution anywhere in kantei:** No LLM stage and no harness step executes project code, builds, tests, containers, or browsers (see [ADR-0004](ADR-0004-read-only-review-cutover.md)).
4. **Explicit degradation accounting:** Same-family fallback is always labeled `same_family_degraded` and never silently merged with cross-family metrics.
5. **Fail-closed budgets:** Token, turn, stuck-loop, or timeout exhaustion yields `verdict: "incomplete"` (exit code `3`), never unverified blocking findings.
6. **Zero ping-pong:** Any candidate contradicting `--decision-log` without a superseding `--pr-context` requirement change is deterministically rejected as `contradicts_prior_round`.

