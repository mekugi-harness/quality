# CONTRACT: CLI & Output Schema

> **Status:** Target clean-break contract (schema `v2.0`, per [ADR-0004](ADR-0004-read-only-review-cutover.md); not yet shipped in runtime code).

## 1. CLI Surface

```text
kantei run [options]
kantei challenge [options]
kantei plan [options]
kantei evidence [options]
kantei doctor [options]
```

### Offline review plan

Use `kantei plan` to inspect blocking review coverage before starting
checks or inference. It needs local Git data and skips backend setup,
UI audits, static gates, indexing, and review stages.

- `--repo`, `--base`, and `--head` select the same range as `run`.
- Use `--staged` or `--working-tree` to replace the head with a snapshot.
  These modes are mutually exclusive. Both default the base to `HEAD`.
  The working tree includes untracked files unless Git ignores them.
- Both commands use Git rename detection with its 50% similarity threshold
  and a limit of 1,000 for the exhaustive search. A move counts once under
  its destination. A copy counts as an addition, even when local Git
  settings enable copy detection or disable rename detection.
- Both commands use the reviewed snapshot's `[diff]` config. Only a
  checked-out `HEAD` without a committed config can use the file on disk.
  Config files must use UTF-8.
- Git input resolution uses local objects and disables Git transport.
  In a partial clone, download any missing objects before planning or
  reviewing. An unavailable committed config or a missing blob needed
  for the diff stops planning with exit code `3`. Invalid refs and
  malformed config use exit code `2`.
- `--max-truncated-files N` overrides `[diff].max_truncated_prod_files`.
  `--allow-oversized-diff` previews how bypassing the guard affects
  coverage. Neither option changes shard assignments.

Markdown is the default. With `--format json`, stdout contains a plan
with the following fields and no patch text or review verdict.

- `target` identifies the repository and resolved refs and commits.
  `files_changed` counts all changed files, including `deleted_files`.
- `shards` lists each shard's zero-based `id`, subsystem `label`,
  assigned `files`, and patch `bytes`. Markdown numbers shards from one.
  `prod_files_included` counts assigned production files.
- `test_files` can receive advisory review. `excluded_generated_files`
  combines generated files, artifacts, and `[diff].exclude_globs` matches.
- `truncated_prod_files` includes `overflow_prod_files`. Overflow means
  some production files have no shard. In that case `coverage_incomplete`
  is true, even with `allow_oversized_diff` enabled.
- `max_shards`, `max_shard_bytes` (minimum 1024), and
  `max_truncated_prod_files` (null means unlimited) are effective limits.
- `guard.status` is `pass`, `warning`, or `blocked`. Warnings and blocks
  include a `guard.message`. Overflow or exceeding the truncation limit
  blocks review unless bypassed. Otherwise, three or more truncated
  files trigger a warning.

A blocked plan still prints in full and exits with code `2`. A passing
plan or a warning exits with code `0`. Invalid input and runtime failures
produce an error on stderr without a plan.

### Offline evidence

`kantei evidence` prints the embedded Kagami results for a Git diff.
It accepts the same Git targets and snapshots as
[the review plan](#offline-review-plan), with the same local object,
rename and config rules. It skips authentication, checks and inference.
It uses the full diff before review sharding. The shard guard and its
CLI options apply only to `plan` and `run`.

The reviewed `[diff].exclude_globs`, test paths and generated files
limit which production changes can trigger a code result. Other files
can still supply graph context. The reviewed `[kagami]` settings
control indexing, confidence and similarity.

Markdown is the default. With `--format json`, stdout contains
`target` and `files_changed` as in the plan, a Kagami `diagnostic`
and five advisory sections. There is no review verdict or patch.
Source spans and boundary line ranges are one-based and inclusive.

- `dead` lists newly dead symbols in changed production files.
  Subtraction accounts for recognized renames and line shifts.
  A declaration can lose its last caller outside the edited lines.
- `unchanged_dead` looks for helpers orphaned by production deletions
  in scope. Excluded changes cannot supply former callers or suppress
  results from eligible files.
  Status `ok` includes symbols with up to five `former_callers_in_diff`
  each, traced up to six hops. Their `base_line` identifies the former
  caller declaration. An optional `via` gives intermediate symbols.
  Status `empty` means the pass found no attributed rows, `skipped`
  gives a reason such as insufficient time or changed ignore rules,
  `suppressed` gives the `raw_count` when it exceeds 25, and `error`
  means the pass failed.
- `similar` lists head pairs where a function span overlaps an added
  line or an interior deletion anchor. A comment inside an existing
  duplicate can qualify. The other function may be unchanged. Kagami
  samples large groups and does not compare pairs against the base.
- `doc_diagnostics` lists new document issues, including broken links
  and anchors in unchanged files that reference a changed target.
- `boundaries` shows callers, callees and language bridges for changed
  symbols. Analysis considers up to 200 symbols and reports up to 30.
  Each symbol lists up to eight files per direction and eight bridges.
  When the analysis limit applies, connected symbols take priority
  and files take turns. A review can also show critics short excerpts
  from production callers at the pinned head. The offline report
  contains only the boundary data, not the source excerpts.

`dead` and `doc_diagnostics` each show up to 25 `symbols` with a
`total_dead` count. `unchanged_dead` shows up to 10 `symbols` with
`total_unchanged_dead`. `similar` shows up to 15 `pairs` with
`total_pairs`. Counts precede row limits. A section's `truncated` flag
marks a row limit or an early stop during boundary analysis. The nested
lists of callers, files and bridges have independent limits without
flags. A null section means no report was produced. Unsupported
languages and source blobs over 4 MiB can be skipped.

Check `diagnostic.status` and the process exit code together.

- `ok` and `skipped` exit with `0`, including when results are
  limited. An empty diff skips indexing and reports `skipped`.
- `error` exits with `3`. The report includes the reason and any
  usable rows. This covers invalid pinned `.kagami.toml` and index
  failures. Timings in `diagnostic.message` vary between runs.
- Invalid arguments, refs or `.kantei.toml` exit with `2`. Git
  failures before analysis exit with `3`. Both cases emit an error
  on stderr without a report.

### Core Options (Planned)
- `--repo <path>`: Path to the target git repository (default: current working directory).
- `--base <ref>`: Base git ref for comparison (default: repository default branch, or `HEAD` for `--staged`, `--working-tree`, and `--patch`).
- `--head <ref>`: Head git ref for comparison (default: `HEAD`).
- `--patch <path|->`: Apply a unified diff/patch file (or `-` to read from stdin, e.g. `mchanges amber1..amber3 | kantei run --patch -`) into an unreferenced ephemeral git commit without modifying the index or working tree. Conflicts with `--staged` and `--working-tree`. When `--base` is omitted and forward application onto `HEAD` fails on a dirty working tree, Kantei reverse-applies the patch onto an ephemeral working-tree snapshot to preserve the exact diff range and surrounding context.
- `--pr-context <path>`: Optional JSON or Markdown file. Lead with the
  user or agent task and its expected result. Name non-goals, intentional
  removals and what belongs to a different PR in the stack. Blocking
  critics see the first 4 KiB after trimming whitespace. The Falsifier
  sees the full file. The Approach Challenger can shorten or omit the
  text to fit its budget.
- `--decision-log <path>`: Reuse one log per change across rounds. Keep the file outside the repository; preflight rejects paths present in either reviewed tree. Prevents round-to-round self-contradiction and triggers `circuit_breaker` after three consecutive rounds reporting findings on the same file.
- `--approach` / `--no-approach`: Override `[approach].mode` for
  `kantei run`. Choose `auto` (default), `always` or `off` in the
  reviewed `.kantei.toml`. An error here does not change the verdict.
- `--format <json|markdown>`: Output format (default: `json` for `run`, `markdown` for `plan`/`evidence`/`challenge`/`doctor`).
- `--max-critic-steps`, `--max-xbound-steps`, `--max-falsifier-steps`: Limit evidence turns per reviewer. Each falsifier gets 14 by default. The CLI treats zero as one turn; `.kantei.toml` rejects zero. One turn can batch multiple lookups, and an answer turn is reserved after the final lookup.
- `--no-cache`: Bypass local stage checkpoints for this run. Otherwise, Kantei can reuse completed blocking and advisory stage results for the same revisions, prompt, and inference settings. A Kagami graph error disables reviewer checkpoints.
- `--backend <openai|claude>`: Inference backend SDK (default: `openai`).
- `--fallback-backend <openai|claude>`: Retry once on a `429` before
  a shard completes in `run` or before Stage A completes in `challenge`.
- `-p, --profile <name>`: Harness profile name (`${CODEX_HOME:-~/.codex}/<name>.config.toml` on `openai`, `${CLAUDE_CONFIG_DIR:-~/.claude}/<name>.settings.json` on `claude`).
- `--model <model>`: Primary reviewer model (defaults to harness config `.model` or `gpt-6.3-astra` on `openai`, `opus` on `claude`).
- `--falsifier-model <model>`: Optional override model for the Falsifier stage.
- `--thinking-effort <effort>`: Reasoning effort level (`openai` default `medium`; `claude` default `high`).
- `--service-tier <fast|default|flex>`: Provider service tier (`openai` default `fast`; `claude` default `default`, `flex` rejected with exit `2`).
- `--base-url <url>`: Override the LLM API base URL.
- `--claude-bin <path>`: Explicit path to the `claude` CLI executable when using the Claude backend.

### Standalone Architectural Challenge (`kantei challenge`)

Use the same target flags as `run` (`--repo`, `--base`, `--head`,
`--staged`, `--working-tree`, `--patch`), `--pr-context`, `--timeout-secs`
and primary model and backend options. Both stages use the primary
model. This command ignores `[approach].mode`; it does not use shards,
critics, correctness falsifiers, checkpoints or a decision log.

Kantei prepares a bounded packet of design evidence, including
Kagami boundaries, dead symbols, similar implementations and workspace
manifests. Stage A can inspect the pinned files but not the raw diff.
A separate Stage B checks each proposal against the full diff and
callers. Only upheld proposals appear in the results.

Markdown is the default. With `--format json`, stdout contains:

- `schema_version`, `target`, `backend`, `model`, `thinking_effort`
  and `service_tier` for the assessment.
- `approach_meta` and `approach_findings` as in `run` below.
- `stage_diagnostics` and `usage`, with no correctness `verdict`.

Findings are advisory. Exit `0` means the assessment finished or the
diff was empty (`empty_diff`, no inference). Invalid options, refs or
configuration return `2`. Analysis, runtime, provider, budget or response
errors return `3`. A partial result is not a completed assessment.

### Project Instructions (`[instructions]`)

By default, `kantei run` and `kantei challenge` read `AGENTS.md` and
`CLAUDE.md` from the pinned head. They visit the root and ancestor
directories of changed paths, including both sides of a rename. The
root comes first, followed by directories in path order and files in
configured order. Use relative names without `.` or `..` components.
Only in-tree links resolve. Identical blobs share one excerpt. The
byte limit covers source labels and text, cut at a UTF-8 boundary.

These rules are evidence about repository conventions. They cannot
change tool permissions, proof requirements or response schemas.
Set `enabled = false` to disable automatic inclusion, not to hide files
from the diff or read tools. Configure in `.kantei.toml`:

```toml
[instructions]
enabled = true
files = ["AGENTS.md", "CLAUDE.md"]
max_bytes = 16384

[approach]
mode = "auto" # auto | always | off
```

### Repository Inference Defaults

`run` and `challenge` read `[inference]` from `.kantei.toml` in
the reviewed head, staged index, or working-tree snapshot. If the reviewed
commit is the checked-out `HEAD` and has no config file, Kantei can use an
uncommitted `.kantei.toml` from the repository root.

| Key | CLI override |
| --- | --- |
| `backend` | `--backend` |
| `fallback_backend` | `--fallback-backend` |
| `profile` | `-p` / `--profile` |
| `model` | `--model` |
| `falsifier_model` | `--falsifier-model` (`run` only) |
| `thinking_effort` | `--thinking-effort` |
| `service_tier` | `--service-tier` |

CLI overrides take precedence over the corresponding config keys. Omitted
settings use the built-in defaults for the effective backend and models.
Config values apply to the configured backend (OpenAI if omitted). If
`--backend` switches providers, Kantei ignores the repository's model,
effort, and tier settings. Invalid effective settings fail before inference.
Repository config cannot set the API base URL or the Claude executable.
`kantei doctor` remains a host check and checks both backends by default.

### Side-Effect Guarantees

- `plan`, `evidence`, `challenge` and `run` use a temporary index for
  snapshots.
  The resulting Git objects are unreferenced. Branches and the user's
  index stay in place. Git applies local clean filters when taking a
  working-tree snapshot.
- `evidence` and `challenge` build graphs in memory. They write no
  Kagami index or review checkpoint.
- `kantei run` is **read-only** with respect to the user's working tree and git index (including embedded `kagami` indexing, which reads pinned git objects in memory and never creates `.kagami/` files in the target repository).
- `kantei` never creates worktrees, executes repository commands, runs containers, or launches browsers.
- A completed review updates the specified decision log, including
  a complete rollback with an empty diff. An incomplete review or a
  pre-inference hard stop leaves the prior round intact.

## 2. Exit Codes (Planned)

| Code | Meaning |
| --- | --- |
| `0` | Clean review or successful challenge, plan, evidence or doctor. |
| `1` | `blocking`, `redesign_required`, `circuit_breaker` or failed doctor. |
| `2` | Blocked plan, usage error, configuration error, or invalid Git ref. |
| `3` | Infrastructure, provider, or Kagami evidence analysis failure. |

## 3. JSON Output Schema (`v2.0` Target Cutover)

This schema and its verdict rules apply to `kantei run` under [ADR-0004](ADR-0004-read-only-review-cutover.md).

```json
{
  "schema_version": "2.0",
  "target": {
    "repo": "/path/to/repo",
    "base_ref": "main",
    "head_ref": "HEAD",
    "base_sha": "...",
    "head_sha": "..."
  },
  "routing": {
    "backend": "openai",
    "critic_model": "gpt-6.3-astra",
    "critic_effort": "medium",
    "falsifier_model": "gpt-6.3-astra",
    "falsifier_effort": "medium",
    "service_tier": "fast"
  },
  "verdict": "clean|blocking|redesign_required|circuit_breaker|incomplete",
  "diff_metrics": {
    "files_changed": 0,
    "prod_lines_added": 0,
    "prod_lines_deleted": 0,
    "prod_net_loc_delta": 0,
    "test_lines_added": 0,
    "test_lines_deleted": 0,
    "branch_delta": 0,
    "circuit_breaker_triggered": false,
    "circuit_breaker_files": [],
    "round_change": {
      "prior_prod_lines_added": 100,
      "prod_net_loc_delta": 20,
      "replacement_lines": 15,
      "rewritten_files": ["src/items.rs"],
      "repeated_rewrites": [],
      "prior_blockers": 0,
      "redesign_required": false
    }
  },
  "blocking_findings": [
    {
      "id": "F-001",
      "channel": "cross_file_contract | concurrency_lifecycle | security | local_control_flow | ci_build_or_config",
      "category": "correctness | concurrency | data_loss | security | contract_regression | performance_cliff",
      "severity": "P0 | P1",
      "file": "path/to/file",
      "lines": [10, 24],
      "summary": "Concrete defect description",
      "proof": {
        "type": "reachability_trace",
        "verified": true,
        "evidence": "entry_point -> call_path -> failing_state"
      },
      "falsifier_notes": "Why the finding survived falsification"
    }
  ],
  "doc_and_wording_findings": [],
  "perf_findings": [
    {
      "id": "P-001",
      "file": "path/to/file",
      "lines": [42, 55],
      "kind": "redundant_allocation | full_pass_rescan | repeated_work_in_loop | unnecessary_clone | blocking_on_hot_path",
      "hot_path": "per-delta stream callback",
      "summary": "Concrete hot-path inefficiency description",
      "suggested_fix": "Simple, idiomatic fix without unsafe or complex caching"
    }
  ],
  "test_quality_findings": [
    {
      "id": "T-001",
      "file": "path/to/file_test.rs",
      "lines": [12, 28],
      "kind": "tautological_test | change_detector_test | redundant_test_case | slow_or_sleep_test",
      "test_name": "test_mock_returns_token",
      "summary": "Concrete explanation of why the test is tautological, brittle, redundant, or unnecessarily slow",
      "suggested_fix": "Delete the test or rewrite to assert observable behavior"
    }
  ],
  "bloat_candidates": [
    {
      "id": "B-001",
      "source": "kagami_dead | kagami_similar | advisory_critic",
      "file": "path/to/file",
      "lines": [40, 62],
      "kind": "redundant_validation | dead_branch | speculative_abstraction | defensive_wrapper | duplicate_helper | project_rule",
      "rationale": "Why this code is unnecessary given existing invariants",
      "estimated_loc_saved": 18
    }
  ],
  "rejected_findings": [
    {
      "id": "R-001",
      "summary": "Dropped candidate finding",
      "rejection_reason": "unreachable | already_enforced_at_boundary | intentional_pr_scope | contradicts_prior_round | unverified_trace | banned_category | complexity_not_justified"
    }
  ],
  "approach_findings": [],
  "approach_meta": {
    "status": "ran",
    "gate": {
      "triggered": true,
      "override_mode": "auto",
      "reasons": ["structural_mechanism"],
      "metrics": {
        "prod_added_loc": 90,
        "prod_deleted_loc": 0,
        "prod_net_loc": 90,
        "max_file_added_loc": 90,
        "max_branch_density": 0.16,
        "structural_mechanism_hits": 1,
        "surface_expansion_files": 0
      }
    },
    "candidates_proposed": 1,
    "candidates_upheld": 0,
    "candidates_dropped": 1
  },
  "usage": {
    "input_tokens": 12000,
    "cached_input_tokens": 9600,
    "cache_unreported_input_tokens": 0,
    "interrupted_calls": 0,
    "output_tokens": 450,
    "total_tokens": 12450,
    "stage_calls": 1,
    "code_mode_calls": 2
  },
  "coverage": {
    "shards_total": 1,
    "shards_completed": 1,
    "prod_files_included": 0,
    "truncated_prod_files": [],
    "excluded_generated_files": [],
    "stage_diagnostics": [
      {
        "stage": "kagami | shard_critic_0 | xbound_critic | advisory_critic | falsifier_0 | approach",
        "status": "ok | error | skipped",
        "message": "",
        "input_tokens": 12000,
        "cached_input_tokens": 9600,
        "output_tokens": 450,
        "cache_hit_pct": 80.0
      }
    ]
  }
}
```

The `usage` totals include reported turns from interrupted calls.
`interrupted_calls` counts sidecars that started but returned no result.
`cached_input_tokens` counts known hits only. If the provider omits
cache counters, `cache_unreported_input_tokens` records the corresponding
input volume and the overall hit rate is unknown. Such stage rows omit
both cache fields. An explicit zero is a measured miss. Checkpoint reuse
is a separate diagnostic and does not consume model tokens.

The [Approach Challenger](SPEC-0002-approach-challenger.md) reports `ran`, `disabled`, `gated_out`
or `skipped_error` in `approach_meta.status`. The last includes an
`error` message. The gate gives the effective mode, structural metrics
and reasons. Each upheld finding has an `A-` ID, `blocking: false`,
a concrete alternative and the strongest defense considered.

For a nonempty diff with no production shards, the advisory critic
must complete or the verdict is `incomplete` (exit 3). Only that critic
reviews test hunks. A complete cached review counts. Advisory findings
remain non-blocking.

## 4. Finding & Proof Invariants

The `bloat_candidates` list includes newly dead symbols in changed
and unchanged files (`kagami_dead`) and new structural matches
(`kagami_similar`). Among the bounded head pairs shown by `evidence`,
Kantei looks for a new function or a pair that did not meet the
configured threshold at the base. Kantei follows Git renames and
matches by function name. A removed helper with an identical normalized
body can explain a rename within its file. If both helpers were edited,
Kantei prefers the new or structurally changed one over a comment-only
edit. It reports a changed span once. These estimates are not proof
that code is safe to delete.

The advisory critic adds semantic simplifications and concrete project
rule violations (`advisory_critic`). Its response cannot relabel
deterministic rows. Failed or missing responses leave them intact.

- **No proof, no block:** A blocker needs a `reachability_trace`
  corroborated against the pinned head and Kagami graph. At least
  one hop must cover the reported location. For removed code, report
  a surviving affected caller or contract, not a deleted span. Cite
  `path:line (symbol)` or `path:start-end (symbol)`. For a local
  identifier that the graph cannot resolve, Kantei can check the
  identifier token in the cited source range. A single line at the
  start of a definition can stand for its span. This check does not
  create new graph edges. Uncorroborated traces are rejected with
  `unverified_trace`.
- **Non-blocking channel isolation:** `doc_and_wording_findings`, `perf_findings`, `test_quality_findings`, and `bloat_candidates` are non-blocking channels and must not flip `verdict` to `blocking`. Severe algorithmic/OOM/blocking cliffs remain in `blocking_findings` (`category: "performance_cliff"`); moderate hot-path inefficiencies go to `perf_findings` (entries whose `file` does not exist at `head_sha` or `base_sha` or whose `hot_path` is empty are dropped); tautological, change-detector, redundant, or unnecessarily slow tests go to `test_quality_findings` (entries whose `file` does not exist at `head_sha` or `base_sha`, whose `test_name` or `summary` is empty, or whose `kind` is unrecognized are dropped). Cold-path micro-optimizations and bloat-inducing hacks are prohibited.
- **Anti-ping-pong invariant:** Any candidate finding that contradicts an entry in `--decision-log` must be rejected with `contradicts_prior_round` unless the underlying requirement explicitly changed.
- **Repeated rounds:** Three consecutive rounds reporting findings on the
  same file stop review before inference. Only this hard stop sets
  `circuit_breaker_triggered` and lists `circuit_breaker_files`.
- **Growth:** `round_change` compares the latest two rounds, not the
  first and last. For a fixed base, subtract the prior production net
  from the new net. For each production file changed between heads,
  count the smaller of added and deleted lines as replacements. Report
  rewrites in consecutive fix rounds separately. Unavailable replacement
  counts are null. Without comparable prior metrics, the net is null
  and the guard conservatively compares gross additions instead.
- **Pause:** When the preceding round added at least 20 production lines
  and reported blocking findings, net production growth above 15% of those
  additions triggers a growth assessment. Approach Challenger (unless
  disabled) and the Unified Advisory Critic assess simpler alternatives. A
  completed review returns `redesign_required` even if new blockers also
  exist. Preserve those findings and halt automatic fixes.
- **Banned categories:** Style nits, formatting, speculative future-proofing, and defensive checks on trusted internal paths are rejected by schema/policy and recorded only under `rejected_findings` if emitted by the critic.

## 5. Versioning & Compatibility

- `schema_version` follows `major.minor`. Additive fields increment `minor`; breaking renames or semantic changes increment `major`.
- Consumers should ignore unknown fields and branch strictly on `verdict` and `blocking_findings`.
