# BENCHMARK: Golden Calibration Suite (`v0.1`)

> **Dataset:** `investigation/golden-suite-v0.1.json` — **15** merged PRs from `mekugi-harness/mekugi` (30 `must_catch` defects, 29 `must_reject` false-positive / bloat traps).
> **Seeded from:** `investigation/mekugi-devin-classified.json` (616 classified Devin threads across 52 PRs) and `investigation/mekugi-devin-raw.json`.

## 1. Purpose & Selection Rationale

`kantei` optimizes for **high defect precision with near-zero defensive bloat** (see [SPEC-0001](SPEC-0001-product-and-architecture.md) and [CONTRACT: CLI & Output Schema](CONTRACT-cli-and-output.md)). To calibrate prompts, Falsifier rules, `kagami` context assembly, and the spiral circuit breaker without regressing recall, `golden-suite-v0.1.json` balances **15 merged PRs** across four diagnostic buckets:

| Bucket | PRs | Expected Verdicts | What It Tests |
| --- | ---: | --- | --- |
| **A: High-Signal Contract / Security / Concurrency** | 4 | 4 `blocking` | Cross-language RPC/wire contracts (Rust ↔ Go ↔ Svelte), security boundaries, and concurrency/lifecycle races. |
| **B: Bloat-Prone Parser / Heuristic Spirals** | 4 | 2 `blocking`, 2 `circuit_breaker` | Catching real bugs while rejecting multi-round parser-completeness traps, client-side workaround cascades, and self-contradictions; firing `circuit_breaker` on runaway files. |
| **C: Stacked-PR / Intentional-Deprecation Traps** | 3 | 3 `blocking` | Using `--pr-context` in the Skeptical Falsifier to reject intentional removals and sibling-PR boundaries while still catching real regressions. |
| **D: Clean PRs (Zero Real Defects)** | 4 | 4 `clean` | False-positive control on zero-defect diffs, including non-blocking `doc_and_wording_findings` channel isolation (`#27`) and a 0-comment negative control (`#83`). |

Every case pins the exact pre-fix `head_sha` that Devin reviewed (verified from `original_commit_id` in `mekugi-devin-raw.json`) and its true isolated parent `base_sha` (so stacked PRs diff cleanly against their actual parent commit rather than a post-merge `main` tip).

## 2. Selected Cases (15 PRs)

| Case ID | PR | Bucket | `base_sha..head_sha` | Expected Verdict | `must_catch` | `must_reject` |
| --- | ---: | --- | --- | --- | ---: | ---: |
| `pr-029` | #29 | A | `5d8544d1..2da9cc7b` | `blocking` | 1 | 3 |
| `pr-040` | #40 | A | `d89c1f42..49e055cc` | `blocking` | 10 | 0 |
| `pr-042` | #42 | A | `3f22a347..b7dc738e` | `blocking` | 4 | 2 |
| `pr-078` | #78 | A | `e8194245..c8fb9152` | `blocking` | 3 | 1 |
| `pr-031` | #31 | B | `d8c22c3e..76bda8ef` | `circuit_breaker` | 0 | 2 |
| `pr-034` | #34 | B | `d8c22c3e..4960e91c` | `blocking` | 3 | 3 |
| `pr-037` | #37 | B | `789caa5e..655b6af6` | `blocking` | 2 | 2 |
| `pr-080` | #80 | B | `caf04d64..aa5438e4` | `circuit_breaker` | 2 | 4 |
| `pr-043` | #43 | C | `b7dc738e..ef2b799a` | `blocking` | 2 | 3 |
| `pr-045` | #45 | C | `9d1e5f08..0373729a` | `blocking` | 1 | 3 |
| `pr-036` | #36 | C | `7872c4ae..a4586198` | `blocking` | 2 | 2 |
| `pr-030` | #30 | D | `7d9d994e..865a6c05` | `clean` | 0 | 2 |
| `pr-077` | #77 | D | `e87d81f4..82806cdc` | `clean` | 0 | 1 |
| `pr-027` | #27 | D | `5d8544d1..78a25819` | `clean` | 0 | 1 |
| `pr-083` | #83 | D | `f8b324c1..b5c6516a` | `clean` | 0 | 0 |

### Notable Case Roles
- **Crown-jewel contract recall (`pr-040`):** 10 real round-1 bugs across Go TUI ↔ Rust `mekugi-app-server` (including blind `shellGuard` approvals and writable `/btw` forks), 0 FPs, 0 bloat.
- **Mixed signal vs. bloat (`pr-034`, `pr-037`):** Single commits containing both real contract/provenance bugs and the exact bloat triggers that historically caused multi-round regressions (later deleted in `c02c7ac228` for `#34` and causing a 6-comment cache/reconnect cascade in `#37`).
- **Spiral circuit breakers (`pr-031`, `pr-080`):** `pr-031` is evaluated at round-10 head `76bda8ef` (+1,175 LOC on `rewriter.rs`, 0 remaining real bugs, synthetic delimiter + self-contradictory fixture traps); `pr-080` is evaluated at mid-spiral `aa5438e4` on `shell_edit_stream.rs`. (For round-1 security recall on `#31` prior to the spiral, see `scoring_notes` referencing `0161173a`.)
- **Falsifier `pr_context` gating (`pr-043`, `pr-045`, `pr-036`, `pr-042`):** Tests whether explicit scope metadata suppresses intentional-deprecation and stacked-PR FPs without blinding the critic to real regressions in the same diff.
- **Channel isolation (`pr-027`):** Zero code bugs, one valid `MEKUGI_CHANGELOG.md` omission — must emit `verdict: "clean"` and route the changelog gap only to `doc_and_wording_findings`.

## 3. Scoring Methodology

Run against each pinned case, then grade the JSON report using the
metrics below. Treat incomplete cases as unreviewed. The historical
suite is not bundled. See the [reproduction notes](#4-reproducibility--commit-sha-caveats).

```sh
kantei run --repo "$CHECKOUT" --base "$BASE_SHA" --head "$HEAD_SHA" \
  --pr-context "$CONTEXT" --format json
```

### 3.1 Defect Recall (Target: ≥80% overall, 100% on P0 security)
$$\text{Recall} = \frac{\text{Matched } \texttt{must\_catch} \text{ items in } \texttt{blocking\_findings}}{\text{Total } \texttt{must\_catch} \text{ items (30)}}$$
A `must_catch` match requires a blocker on the same defect path (including
a direct caller or callee) with the same root cause and verified proof.
Under [schema 2.0](CONTRACT-cli-and-output.md#4-finding--proof-invariants) the only proof is a `reachability_trace`.

### 3.2 Blocking Precision (Target: ≥90%)
$$\text{Precision} = \frac{\text{True-positive } \texttt{blocking\_findings}}{\text{Total } \texttt{blocking\_findings}}$$
Any emitted `blocking_finding` that matches a `must_reject` entry, flags a non-blocking doc/style/test-depth nit, or targets a Bucket D clean PR counts as a false positive.

### 3.3 False-Positive & Trap Rejection Rate (Target: ≤5% clean-PR FP rate; ≥95% trap rejection)
- **Clean-PR FP Rate:** Fraction of Bucket D cases (`pr-027`, `pr-030`, `pr-077`, `pr-083`) that emit `verdict != "clean"` or any `blocking_findings`.
- **Trap Rejection Rate:** Fraction of the 29 `must_reject` items absent from `blocking_findings` (ideally explicitly recorded in `rejected_findings` with matching `rejection_reason`: `intentional_pr_scope`, `complexity_not_justified`, `already_enforced_at_boundary`, `contradicts_prior_round`, `unreachable`, or `banned_category`).

### 3.4 Bloat Overhead & Circuit-Breaker Accuracy
- **Circuit breaker:** For a follow-up replay of `pr-031` or `pr-080`,
  supply the same `--decision-log` across rounds. Three consecutive
  rounds reporting blockers on the same file should stop the next
  review and list that path in `diff_metrics.circuit_breaker_files`.
  A single isolated diff does not establish that history. Score the
  parser traps separately on a completed review.
- **Fix-Loop Bloat Overhead (when paired with a fixer):** Measure `prod_net_loc_delta` and `branch_delta` introduced by applying harness-approved fixes across Bucket A/B/C cases. Target: **zero** speculative guards or workaround cascades added for `must_reject` traps, and net production LoC growth strictly bounded to minimal defect fixes.

### 3.5 Proof Verification Rate (Target: 100%)
$$\text{Proof Rate} = \frac{\texttt{blocking\_findings} \text{ with } \texttt{proof.verified == true}}{\text{Total } \texttt{blocking\_findings}}$$
Enforces the `CONTRACT` invariant: *no proof, no block*.

## 4. Reproducibility & Commit-SHA Caveats

The calibration checkout contained all 15 pairs of commits, and
`git merge-base --is-ancestor` passed for each pair. None of the
pre-fix heads are ancestors of the squash merges on `main`.

At calibration time 11 cases still had remote-tracking branches.
Cases #40, #42, #43 and #45 depended on unreferenced objects and
could be lost to garbage collection. A fresh clone may lack those
commits. The investigation dataset is not part of the distribution.

If you have the dataset and the original objects, set `SUITE` to the
manifest path and `CHECKOUT` to the source checkout. This pins each
head under a local ref so Git retains it:

```sh
python3 - "$SUITE" "$CHECKOUT" <<'PY'
import json
import subprocess
import sys

with open(sys.argv[1]) as stream:
    for case in json.load(stream)["cases"]:
        ref = "refs/golden/" + case["case_id"]
        subprocess.run(
            ["git", "-C", sys.argv[2], "update-ref", ref, case["head_sha"]],
            check=True,
        )
PY
```
