# CONTRACT: CLI & Output Schema

> **Status:** Implemented. Report schema `2.0` follows [ADR-0004](ADR-0004-read-only-review-cutover.md).

## 1. CLI Surface

```text
kantei intent [options] DOCUMENT...
kantei run [options]
kantei challenge [options]
kantei plan [options]
kantei evidence [options]
kantei doctor [options]
```

### Intent review before implementation

Run `kantei intent` after drafting a plan, ADR or spec and before acting
on it. This command compares texts, not revisions.

Pass one or more nonblank UTF-8 drafts. Paths start at the working
directory. Use `-` once for stdin. Kantei reloads the active session
by ID, even if the working directory changed:

- **Codex:** `CODEX_THREAD_ID` (otherwise `CODEX_SESSION_ID`).
  Reads the matching rollout JSONL in
  `${CODEX_HOME:-~/.codex}/sessions`.
- **Claude Code:** `CLAUDE_SESSION_ID` or `CLAUDE_CODE_SESSION_ID`.
  If both are set, they must match. Reads `<project>/<id>.jsonl` in
  `${CLAUDE_CONFIG_DIR:-~/.claude}/projects`.
- **Antigravity CLI:** `AGY_SESSION_ID`. Reads `transcript_full.jsonl`
  in `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs`.

No ID, multiple active harnesses, a missing or ambiguous rollout,
invalid JSON or no user text stops the command before inference. Kantei
does not guess from the most recent session.

The provider receives the active conversation text in order and the
full drafts. User messages are the authority. Codex needs user events
or explicitly marked user content, not just a provider role. Claude
Code follows the current branch through compaction and rewinds.

User text includes Claude slash-command arguments and recorded answers
to Codex `request_user_input` and Claude Code `AskUserQuestion`. Kantei
skips Codex answers marked secret and Claude choices marked unanswered
or resolved by timeout. Questions, quoted selections and assistant
replies help resolve references. Other tool results, non-text
attachments, reasoning and compaction summaries are not inputs.

Kantei does not follow links in messages, read Git, load repository
instructions or `.kantei.toml`, expose tools, save a review transcript
or reuse stage checkpoints. Use the provider flags under [Core options](#core-options)
and `--timeout-secs` to override defaults. Only an explicit
`--fallback-backend` permits a switch on a rate limit.

The default is Markdown. With `--format json`, the report includes:

- `schema_version`, `verdict`, `harness`, counts in `user_messages` and
  `assistant_messages`, draft paths in `documents`, plus `backend`, `model`,
  `thinking_effort`, `service_tier`, `stage_diagnostics` and `usage`.
- `findings`: each has a `kind` (`invented_guardrail`, `scope_drift`,
  `contradiction` or `omission`), concrete `impact`, proposed `correction`
  and citations in `messages` and `documents`. At least one user citation
  is required. Only an omission may lack document citations.
- A message citation's `source` is the JSONL line; its `role` is `user` or
  `assistant`. A document citation's `source` is the draft's position on
  the command line. Kantei checks the exact `quote` and computes `line`
  from its first occurrence within that message or document. All numbers
  start at 1. This verifies the text, not the model's interpretation.
  Protect reports containing private quotes.

Exit `0` means `aligned`, `1` means `drift`, and `2` indicates bad inputs or
configuration. Exit `3` means `incomplete` (for example, a provider failure,
malformed answer or unsupported quotation). Valid findings may still
appear in an incomplete report. No verdict changes files or grants
permission to proceed.

### Offline review plan

Use `kantei plan` to inspect blocking review coverage before starting
checks or inference. It needs local Git data and skips backend setup,
source indexing and review stages.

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

### Core options

- `--repo <path>` selects the repository. The default is the working
  directory.
- `--base <ref>` defaults to the repository's default branch, or `HEAD`
  for `--staged`, `--working-tree` and `--patch`.
- `--head <ref>` defaults to `HEAD`. For commit, staged and working-tree
  ranges, the resolved base must equal or be an ancestor of the head.
  Otherwise preflight fails with exit code 2 before inference or any
  decision-log updates. Use an explicit merge base for diverged branches.
  Patch and incremental reviews compare their exact snapshots instead.
- `--patch <path|->` applies a unified patch from a file or stdin to a
  temporary Git index. It conflicts with `--staged` and `--working-tree`.
  If `--base` is omitted and the patch will not apply to `HEAD`, Kantei
  can reverse it on a working-tree snapshot to recover the base.
- `--pr-context <path>`: Optional JSON or Markdown file. Lead with the
  user or agent task and its expected result. Name non-goals, intentional
  removals and what belongs to a different PR in the stack. Blocking
  critics see the first 4 KiB after trimming whitespace. The Falsifier
  sees the full file. The Approach Challenger can shorten or omit the
  text to fit its budget.
- `run --rereview SESSION_ID` uses the prior head as base and checks
  the fix diff plus every previous blocker. Use the same Git repository
  and a local clean or blocking session with an available head. Missing
  revisions, unchanged trees and incomplete sessions fail preflight.
  Do not combine with `--base`, `--patch` or `--decision-log`.
  The report includes `rereview.parent_session_id` and `rereview.checks`
  pairing each `prior_id` with its new finding ID, rejection ID or
  `unverified`. An unresolved check makes the verdict incomplete.
  Other unchanged code is not independently reviewed. The previous
  proof is evidence, not authority. New reviews use current settings.
- `--decision-log <path>` tells `run` to carry decisions across rounds.
  Use a fixed base and a separate file per change outside the repository.
  Preflight rejects paths present in either reviewed tree.
- `--transcript <path>` overrides the default [JSONL record](#side-effect-guarantees) for `run` or
  `challenge`. Give a new filename in an existing directory outside the
  checkout, separate from the decision log and PR context. Use
  `--no-transcript` instead to disable recording.
- `--approach` / `--no-approach`: Override `[approach].mode` for
  `kantei run`. Choose `auto` (default), `always` or `off` in the
  reviewed `.kantei.toml`. An invalid mode is a configuration error
  (exit `2`). A failed challenger stage cannot change the verdict.
- `--format <json|markdown>` defaults to JSON for `run` and Markdown
  for the other commands.
- `--timeout-secs` sets the review time after preflight (minimum 30,
  default 420). The limit includes retries. In `[budgets]`, set
  `timeout_secs` and optionally `critic_budget_fraction` (default 0.65,
  range 0.2 to 0.9) to leave time for falsification.
- `--max-critic-steps` (default 24), `--max-xbound-steps` (default the
  larger of the critic limit and 36) and `--max-falsifier-steps`
  (default 14) limit evidence turns per reviewer in `run`. One turn can
  batch multiple lookups. A final answer turn follows the last lookup.
  The CLI treats zero as one turn. Config rejects zero.
- A reviewer can restart its model context once inside the same deadline.
  After a lookup, Kantei reserves 16,384 tokens in a 252,000
  token window. It counts reported input (including cache hits), output
  and one token per new tool output byte until the next usage report.
  A provider context overflow after evidence was collected can also
  trigger recovery. A fresh context keeps the original task, instructions,
  diff and schema plus bounded lookup excerpts and open questions. It
  gets only the remaining turns. If the initial prompt overflows or the
  new context runs low again, the stage fails. Required stage failures
  mean incomplete.
- `--no-cache` bypasses local stage checkpoints for `run`. Normally,
  completed blocking and advisory critic stages can be reused for
  matching revisions, prompts and inference settings. A Kagami graph
  error disables these checkpoints.
- `--backend <openai|claude>` selects the provider (default OpenAI).
- `--fallback-backend <openai|claude>` permits one alternate provider
  on a `429` in `intent` or Stage A of `challenge`. In `run`, every shard must
  hit a rate limit, with no other blocking stage error or retained
  candidate. A switch uses the time left on the original clock.
- `-p` or `--profile <name>` selects a harness profile. OpenAI reads
  `${CODEX_HOME:-~/.codex}/<name>.config.toml`. Claude reads
  `${CLAUDE_CONFIG_DIR:-~/.claude}/<name>.settings.json`.
- `--model` sets the primary model. Built-in defaults are `gpt-6.3-astra`
  for OpenAI and `opus` for Claude. `--falsifier-model` overrides the
  correctness falsifier in `run` only.
- `--thinking-effort` defaults to `medium` for OpenAI and `high` for Claude.
- `--service-tier <fast|default|flex>` uses `default` for both providers
  unless configured. OpenAI maps `fast` to `priority`. Claude rejects
  `flex` with exit `2`.
- `--base-url` overrides the API endpoint. `--claude-bin` selects the
  Claude CLI executable.

### Standalone Architectural Challenge (`kantei challenge`)

Use the same target flags as `run` (`--repo`, `--base`, `--head`,
`--staged`, `--working-tree`, `--patch`), `--pr-context`, `--timeout-secs`
and either transcript option, plus the primary model and backend
options. Both stages use the primary model. This command ignores
`[approach].mode`;
it does not use shards, critics, correctness falsifiers, checkpoints
or a decision log.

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

Explicit CLI settings win. For the model, effort and tier, an explicit
`--profile` takes priority over repository values. A profile selected by
the repository instead supplies defaults for omitted values. In the
absence of a model selection, Kantei can use the harness model before
falling back to the built-in provider default.

Settings apply to the configured backend (OpenAI if omitted). If
`--backend` switches providers, Kantei ignores the repository's profile,
model, effort and tier settings. Invalid effective settings fail before
inference. Repository config cannot set the API URL or Claude executable.
[`doctor`](SPEC-0003-doctor-and-browser-ui.md) checks the host, not repository defaults.

### Side-Effect Guarantees

- Git snapshots use a temporary index and create unreferenced objects.
  Branches, the working tree and the user's index stay in place.
  Git applies local clean filters when taking a working-tree snapshot.
- No command builds the reviewed project, runs its tests, creates
  worktrees or launches containers or browsers. Embedded Kagami analysis
  runs in memory without writing a `.kagami` index.
- `run` can write and prune stage checkpoints in the user cache unless
  `--no-cache` is set. Other commands do not use them.
- By default, `run` and `challenge` create a new JSONL file in
  `$XDG_STATE_HOME/kantei/rollouts` (fallback:
  `~/.local/state/kantei/rollouts`) and print its path on stderr.
  New files use mode `0600` on Unix. Kantei never overwrites a file
  or stores a transcript in the checkout. Failure to open the default
  path produces a warning. Failure to open an explicit `--transcript`
  path stops the command before inference. A later write error stops
  recording, not the review.
- The `start` row identifies the command, time and pinned revisions.
  For default-path reviews it also stores `session_id` and `repository`,
  the absolute path of the shared Git directory. Linked worktrees can
  reuse a session, but moving that directory breaks the identity check.
  Provider stages log a `request` with the expected schema, model,
  effort and service tier. Each `turn` records reported token counts.
  A `context_recovery` row records the stage, reason and remaining
  evidence turns without saving lookup contents.
  A cumulative count replaces earlier
  counts for that call. Each `response` records the stage, request key,
  backend, model, elapsed milliseconds, source (`provider` or `cache`),
  budget status and final `text` before parsing. The `report` row holds
  the JSON report, even on incomplete reviews. Interrupted runs may
  contain only earlier rows. Kantei omits input prompts, tool exchanges
  and routing tokens. It masks known provider credentials. Review text
  can contain sensitive source excerpts. Protect and remove these
  files when finished. Only a default-path `run` creates a reusable
  `session_id`, shown in JSON and Markdown. Older default runs use the
  filename without `.jsonl` as the ID. Follow-ups read the session header
  and final report, not intermediate model replies. They can send prior
  findings and proof to the selected provider.
- A completed review updates the specified decision log, including
  a complete rollback with an empty diff. An incomplete review or a
  pre-inference hard stop leaves the prior round intact.

## 2. Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Aligned intent, clean review or successful command. |
| `1` | `drift`, `blocking`, `redesign_required`, `circuit_breaker` or failed doctor. |
| `2` | Blocked plan, usage error, configuration error, or invalid Git ref. |
| `3` | Incomplete review, assessment, evidence or runtime failure. |

## 3. JSON output schema (`2.0`)

The following example shows a `run` report with illustrative values.
The list of stage diagnostics is shortened. `round_change` is omitted
when no previous round can be compared.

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
    "service_tier": "default"
  },
  "verdict": "blocking",
  "diff_metrics": {
    "files_changed": 3,
    "prod_lines_added": 90,
    "prod_lines_deleted": 30,
    "prod_net_loc_delta": 60,
    "test_lines_added": 18,
    "test_lines_deleted": 1,
    "branch_delta": 6,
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
      "channel": "cross_file_contract",
      "category": "correctness",
      "severity": "P1",
      "file": "src/items.rs",
      "lines": [10, 24],
      "summary": "The export drops empty items.",
      "proof": {
        "type": "reachability_trace",
        "verified": true,
        "evidence": "main.rs:41 (run) -> src/items.rs:14 (export) skips ''"
      },
      "falsifier_notes": "The caller accepts empty items."
    }
  ],
  "doc_and_wording_findings": [
    {
      "id": "D-001",
      "file": "README.md",
      "lines": [5, 5],
      "summary": "The example still uses the old option."
    }
  ],
  "perf_findings": [
    {
      "id": "P-001",
      "file": "src/items.rs",
      "lines": [42, 55],
      "kind": "repeated_work_in_loop",
      "hot_path": "per-item formatting",
      "summary": "Rebuilds the column map on every row.",
      "suggested_fix": "Build it once before iterating."
    }
  ],
  "test_quality_findings": [
    {
      "id": "T-001",
      "file": "tests/export.rs",
      "lines": [12, 28],
      "kind": "tautological_test",
      "test_name": "test_mock_returns_token",
      "summary": "The test only checks its mock.",
      "suggested_fix": "Assert the exported rows instead."
    }
  ],
  "bloat_candidates": [
    {
      "id": "B-001",
      "source": "kagami_dead",
      "file": "src/items.rs",
      "lines": [60, 77],
      "kind": "dead_branch",
      "rationale": "No remaining callers of format_legacy.",
      "estimated_loc_saved": 18
    }
  ],
  "rejected_findings": [
    {
      "id": "R-001",
      "file": "src/items.rs",
      "summary": "A negative count would wrap.",
      "rejection_reason": "already_enforced_at_boundary",
      "notes": "The parser checks the range before dispatch."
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
        "prod_deleted_loc": 30,
        "prod_net_loc": 60,
        "max_file_added_loc": 90,
        "max_branch_density": 0.156,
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
    "stage_calls": 6,
    "code_mode_calls": 12
  },
  "coverage": {
    "shards_total": 1,
    "shards_completed": 1,
    "prod_files_included": 2,
    "truncated_prod_files": [],
    "excluded_generated_files": [],
    "stage_diagnostics": [
      {
        "stage": "shard_critic_0",
        "status": "ok",
        "message": "",
        "input_tokens": 2000,
        "cached_input_tokens": 1600,
        "output_tokens": 90,
        "cache_hit_pct": 80.0
      }
    ]
  }
}
```

`verdict` is `clean`, `blocking`, `redesign_required`, `circuit_breaker`
or `incomplete`. Check coverage as well as the verdict. Diagnostic
statuses include `ok`, `warning`, `skipped` and `error`. Stages include
`kagami`, `shard_critic_N`, `xbound_critic`, `advisory_critic`,
`falsifier_N` and `approach`. Cross-boundary step exhaustion alone is a
warning if all shard critics completed.

Each inference stage expects one complete JSON object. A malformed
blocking critic reply makes the review incomplete. If the object is
complete but an individual candidate is malformed, the diagnostic
identifies the first invalid array index and the retained count.
Valid candidates still go to the falsifier. Kantei never fills in a
missing severity, counts the shard as complete or caches that reply.

The `usage` totals include reported turns from interrupted calls.
`interrupted_calls` counts sidecars that started but returned no result.
`cached_input_tokens` counts known hits only. If the provider omits
cache counters, `cache_unreported_input_tokens` records the corresponding
input volume and the overall hit rate is unknown. Such stage rows omit
both cache fields. An explicit zero is a measured miss. Checkpoint reuse
is a separate diagnostic and does not consume model tokens.

The [Approach Challenger](SPEC-0002-approach-challenger.md#5-output-contract) reports `ran`, `disabled`, `gated_out`
or `skipped_error` in `approach_meta.status`. The last includes an
`error` message. The gate gives the effective mode, structural metrics
and reasons. Each upheld finding has an `A-` ID, `blocking: false`,
a concrete alternative and the strongest defense considered.

For a nonempty diff with no production shards, the advisory critic
must complete or the verdict is `incomplete` (exit 3). Only that critic
reviews test hunks. A complete cached review counts. Advisory findings
remain non-blocking.

### Finding values

- Blocking channels: `cross_file_contract`, `concurrency_lifecycle`,
  `security`, `local_control_flow` and `ci_build_or_config`. A blocker
  has severity `P0` or `P1` and category `correctness`, `concurrency`,
  `data_loss`, `security`, `contract_regression` or `performance_cliff`.
- Performance kinds: `redundant_allocation`, `full_pass_rescan`,
  `repeated_work_in_loop`, `unnecessary_clone` and `blocking_on_hot_path`.
- Test quality kinds: `tautological_test`, `change_detector_test`,
  `redundant_test_case` and `slow_or_sleep_test`.
- Bloat kinds: `redundant_validation`, `dead_branch`,
  `speculative_abstraction`, `defensive_wrapper`, `duplicate_helper`
  and `project_rule`.
- Rejection reasons: `unreachable`, `already_enforced_at_boundary`,
  `intentional_pr_scope`, `contradicts_prior_round`, `unverified_trace`,
  `banned_category` and `complexity_not_justified`.

## 4. Finding & Proof Invariants

The `bloat_candidates` list includes newly dead symbols in changed
and unchanged files (`kagami_dead`) and new structural matches
(`kagami_similar`). Among the bounded head pairs shown by `evidence`,
Kantei looks for a new function or a pair that did not meet the
configured threshold at the base. Kantei follows Git renames and
matches unambiguous function names. A removed helper can explain one
rename with an identical normalized body in the same file. When several
copies are indistinguishable, Kantei assigns those matches in source
order. It prefers a new or structurally changed helper over one with
only a comment edit. It reports a changed span once. These estimates
are not proof that code is safe to delete.

The advisory critic adds semantic simplifications and concrete project
rule violations (`advisory_critic`). Its response cannot relabel
deterministic rows. Failed or missing responses leave them intact.

- **Critic citations:** Check inclusive line pairs against the pinned file
  (head, or base for a deleted file in advisory review). If the end is
  past EOF, recover it only when exactly one decimal prefix gives a valid
  range and at least two trailing digits were appended. Never change a
  valid range or infer a start. Drop invalid advisory locations. This
  recovery does not apply to falsifier proof. Transcripts retain the
  original response.
- **No proof, no block:** A blocker needs a `reachability_trace`
  corroborated against the pinned head and Kagami graph. Kantei
  rejects a missing file or invalid line range before deduplication
  or per-file limits. At least one hop must cover the reported
  location. For removed code, report
  a surviving affected caller or contract, not a deleted span. The
  falsifier supplies a full repository path, inclusive line pair,
  symbol and explanation per hop. Kantei checks the locations, not
  file-like strings in explanations or examples. It renders verified
  hops as `path:line (symbol)` or `path:start-end (symbol)` in the
  report's `proof.evidence` string. For a local
  identifier that the graph cannot resolve, Kantei can check the
  identifier token in the cited source range, including in supported
  source files excluded from the graph. A single line at the start of
  an indexed definition can stand for its span. A cited local must
  occur at the reported location to establish coverage this way.
  This check creates no graph edges. Uncorroborated traces fail with
  `unverified_trace`.
- **Advisory channels:** Documentation, performance, test quality,
  bloat and approach findings never block. Severe performance cliffs
  belong in the blocking channel. Performance findings need a hot path.
  Test quality findings need a test name and summary. Both require a
  recognized kind and a file present at the base or head.
- **Prior decisions:** The falsifier must reject a candidate that
  contradicts a logged decision with `contradicts_prior_round` unless
  the underlying requirement explicitly changed.
- **Repeated rounds:** Three consecutive rounds reporting blockers on
  the same file stop the next review before inference. Only this stop sets
  `circuit_breaker_triggered` and lists `circuit_breaker_files`.
- **Growth:** `round_change` compares the latest two rounds, not the
  first and last. For a fixed base, subtract the prior production net
  from the new net. For each production file changed between heads,
  count the smaller of added and deleted lines as replacements. Report
  rewrites in consecutive fix rounds separately. Unavailable replacement
  counts are null. Without comparable prior metrics, the net is null
  and the guard conservatively compares gross additions instead.
- **Pause:** When the preceding round added at least 20 production lines,
  growth above 15% of those additions triggers a growth assessment.
  Approach Challenger (unless disabled) and the Unified Advisory Critic
  assess simpler alternatives. A completed review returns
  `redesign_required` regardless of either round's blocker count.
  Preserve any findings and halt automatic fixes.
- **Out of scope:** Style nits, speculative future-proofing and
  defensive checks on trusted internal paths are not blockers.

## 5. Versioning and compatibility

`schema_version` follows `major.minor`. Additive fields increment
`minor`. Breaking renames or semantic changes increment `major`. Ignore
unknown fields. For `run`, branch on `verdict` and `blocking_findings`.
An incomplete review is not a clean result.
