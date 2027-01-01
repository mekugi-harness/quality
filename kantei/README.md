# kantei

Check a plan against the user's request before implementation. Once
there's code, review a Git diff or pull request for demonstrable defects
without adding speculative checks.

## Why This Exists

A reviewer prompted to find problems can mistake hypothetical edge cases
for real defects. Fixing every suggestion can leave a project with
redundant checks, wrapper helpers and fallbacks. Kantei limits this by
asking reviewers to prove and challenge findings:

- **Intent review:** Compares drafts with the active conversation and
  checks the model's quotes against the original messages and documents.
- **Isolated diff review:** Reviews `base..head` in fresh, read-only QuickJS
  contexts, independent of the coding agent's conversation history.
- **Cross-language context:** Embeds [Kagami](../kagami/README.md) in memory on pinned
  Git revisions for caller tracing, reachability and similarity checks.
- **Evidence:** A blocking finding needs a source trace corroborated by
  Kagami against the pinned head. A test suggestion is not proof.
- **Review stages:** Critics look for defects. Falsifiers try to
  disprove them. Advisory review covers docs, performance, tests,
  simplifications and project rules. An optional approach challenger
  looks for simpler designs. A decision log tracks earlier rounds.
- **Bloat candidates:** Kagami also reports newly dead symbols and
  duplicates without asking a model. These suggestions do not block
  a review. Check for dynamic callers before removing code.

## Installation

[Install the Quality release](../README.md#install) for all three Linux commands, or
build just `kantei` with stable Rust:

```sh
cargo install --locked --git https://github.com/mekugi-harness/quality kantei
```

From a local checkout, run `just install kantei` at the workspace root.

## Quickstart

To check a proposed plan, use [intent review](#check-the-plan-before-implementation).
To preview coverage of a Git diff, use `kantei plan`. It shows which
production files fit in each shard, which patches would be truncated,
and which files fall outside blocking review. It runs offline without
credentials, project checks, or browser startup.

```bash
kantei plan --base main --head HEAD
kantei plan --staged
kantei plan --working-tree --format json
mchanges amber1..amber3 | kantei plan --patch -
```

For a commit range, the base must be an ancestor of the head. If the
branches diverged, merge or rebase onto the intended base. To review
only branch changes, use `--base "$(git merge-base main HEAD)"`.
Kantei rejects a divergent range before inference or decision-log updates.

`--staged`, `--working-tree`, and `--patch <path|->` compare against
`HEAD` by default. Only `--working-tree` includes untracked,
non-ignored files. When `--base` is omitted and a patch cannot apply
directly onto `HEAD` (for example, a mid-session `mchanges` range on top
of earlier uncommitted edits), Kantei reverse-applies the patch onto an
ephemeral working-tree snapshot to recover its exact base. To review
the same changes, pass the same target options to `kantei run`.

Use `kantei evidence` to find newly unused code, see which callers a
change affects, and spot broken documentation links before review.
It runs the embedded Kagami analysis offline with just Kantei and Git.

```bash
kantei evidence --staged
kantei evidence --base main --head HEAD --format json
```

The Markdown report includes source locations and former callers of
orphaned helpers. Similar functions appear when an edit touches a
matching pair, even if both functions already existed. Check the
[evidence limits](docs/CONTRACT-cli-and-output.md#offline-evidence)
before interpreting an empty list.

Model reviews require Bun 1.2.0 or later and credentials for OpenAI
(`codex login` or `OPENAI_API_KEY`) or Claude (`claude auth login` or
`ANTHROPIC_API_KEY` with the `claude` CLI on `PATH`). By default, `run`
and `challenge` save a private [transcript](docs/CONTRACT-cli-and-output.md#side-effect-guarantees) that may include source
excerpts. Use `--no-transcript` to skip it.

```bash
# Check prerequisites and whether at least one backend is ready
kantei doctor

# Run against the default base..HEAD range with the configured backend
kantei run --format markdown

# Target an explicit range
kantei run --base origin/main --head HEAD --format json
```

Kantei does not run project code, build the app, execute tests or launch
browsers. Verify proposed fixes locally or in CI. For layout checks on
a trusted build, run [Togi](../togi/README.md) separately.

To review a new feature in the latest commit, put its intended outcome
at the start of a file such as `handoff.md`. For example, “The next shift
needs all unfinished tickets.” Kantei can then check whether the new
export drops active tickets even if no existing behavior changed:

```bash
kantei run --base HEAD^ --head HEAD --pr-context handoff.md --format markdown
```

### Check the plan before implementation

Run `kantei intent` in the planning session when the draft is ready,
before adopting a decision or assigning work. For example, if the user
asked for every team member to export tickets, a manager-only rule in
the spec would change who can export.

```sh
kantei intent plan.md
kantei intent adr.md spec.md --format json
printf '%s\n' 'Only managers can export.' | kantei intent -
```

Pass related drafts together. Use `-` once for an unsaved draft on
stdin. Kantei uses the session ID from the environment to reload the
conversation in Codex, Claude Code or Antigravity CLI. A later user
correction changes only the points it addresses. Assistant proposals
are context, not permission.

**Check what you share.** This sends the session's user and assistant
text, including earlier topics, and the full drafts to the selected
provider. Repository settings in `.kantei.toml` do not apply. If you
set `--fallback-backend`, a rate limit can send the same material to a
second provider. Kantei needs Bun, credentials and a readable local
rollout, not a repository. The reviewer has no tools. Kantei saves no
separate transcript, but the report can quote private messages.

A difference returns `1` with the quotes, impact and suggested correction.
Check the evidence and resolve drift in the draft. An aligned review
returns `0`; an incomplete one returns `3`, not approval. See the
[session inputs and JSON report](docs/CONTRACT-cli-and-output.md#intent-review-before-implementation).

### Check the design without a full review

Use `kantei challenge` before polishing a large change. It asks whether
a simpler design could solve the same problem, then checks each proposal
against the real diff, callers, tests and repository rules.

```sh
kantei challenge --staged
kantei challenge --base main --head HEAD --format json
```

This command skips the correctness and advisory critics, so it can
assess a change that exceeds the shard limit. It runs even if
`[approach].mode` is `off`. It reports design alternatives, not a
correctness verdict. Findings return `0`; a failed assessment returns
`3`. See the [challenge contract](docs/CONTRACT-cli-and-output.md#standalone-architectural-challenge-kantei-challenge)
for machine-readable results.

### Follow-up reviews

Copy the session ID from a review with a `clean` or `blocking` verdict.
Commit the fix, then run:

```sh
kantei run --rereview "$session_id" --format markdown
```

This reviews **only the changes since that session** and rechecks every
previous blocker, even if the code moved. It is not a new review of the
whole branch. Pass `--staged` or `--working-tree` for uncommitted fixes.
Supply `--pr-context` again if the intent matters. Runs that use the
default transcript location print a new ID. Keep the original private
rollout until you finish.

For a full review each round, keep the base fixed and reuse one decision
log per change instead. Store the log
outside the repository so it cannot enter a working-tree review.
Kantei records reported blockers and considers prior decisions when
checking follow-up findings. It does not import test results.

```bash
# First review
state=$(mktemp -d)
base=$(git rev-parse origin/main)
kantei run --base "$base" --decision-log "$state/decisions.json"

# After committing the fix
kantei run --base "$base" --decision-log "$state/decisions.json"
```

If the prior round added at least 20 production lines and net growth
exceeds 15% of those additions, Kantei still reviews the change. It
can return `redesign_required` even if neither round found blockers.
Read the findings and stop automatic fixes on that verdict.
Reassess the root cause and simpler alternatives. Repeated reports on
the same file for three consecutive rounds stop the next review before
inference (`circuit_breaker`).

### Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Aligned intent, clean review or successful command |
| `1` | `drift`, `blocking`, `redesign_required`, `circuit_breaker` or failed doctor |
| `2` | Configuration or preflight error |
| `3` | Incomplete review, failed assessment or runtime error |

`kantei plan` prints the [coverage plan](docs/CONTRACT-cli-and-output.md#offline-review-plan)
even when the diff is too large for review and the command exits with
code `2`. A warning alone leaves the exit code at `0`.

To diagnose an incomplete `run` or `challenge` without repeating it, open the
JSONL file named on stderr. Match the failed stage's `request` schema to
its `response` text. Even a malformed answer is saved before parsing.

Kantei keeps these files in `$XDG_STATE_HOME/kantei/rollouts` or
`~/.local/state/kantei/rollouts`. To save one elsewhere, pass
`--transcript PATH` with a new filename outside the checkout.
Protect these files and delete them when no longer needed.
`--no-cache` does not disable transcripts.

Evidence is advisory. Candidates still return `0`. If analysis fails,
the command prints the reason and any usable evidence, then exits with
code `3`. In JSON, check `diagnostic.status` before using the results.

For a diff that exceeds shard capacity, preflight reports the deleted and
non-deleted file counts for the full range. Review smaller ranges using
`--base <ref> --head <ref>`, or scope shard coverage with narrow
`[diff].exclude_globs` in the reviewed head's `.kantei.toml`.
Deleted production files still count toward shard capacity.
`--allow-oversized-diff` bypasses the guard, but overflow leaves review
coverage incomplete.

## Configuration (`.kantei.toml`)

Place an optional `.kantei.toml` at the repository root to set inference
defaults, tune diff sharding or configure embedded Kagami analysis.

By default, diff reviewers see up to 16 KiB of engineering rules from
`AGENTS.md` and `CLAUDE.md` at the pinned head, from the repository
root down to directories containing changed files. These rules provide
evidence, not permission to run commands or change the review format.
Set `[instructions].enabled = false` to omit this context.

`[approach].mode` controls architectural review during `kantei run`:

- `auto` (default) checks for large or concentrated additions, dense
  control flow, complex new state with few callers and follow-up growth.
- `always` requests it on every non-empty review.
- `off` skips it.

Use `--approach` or `--no-approach` to override the setting once.
If architectural review fails, check `approach_meta.error` and the
stage diagnostics. This does not change the correctness verdict.

For example, add this section to use Claude for plain `kantei run` commands:

```toml
[inference]
backend = "claude"
fallback_backend = "openai"
model = "opus"
thinking_effort = "high"
service_tier = "default"
```

All fields are optional. The falsifier uses the primary model unless you
set `falsifier_model`.
Set `fallback_backend` (or `--fallback-backend`) to retry on another
provider with its default model, effort and tier. In `run`, every shard
must have hit a rate limit (`429`). A partial answer, cross-boundary
candidate or other blocking error prevents the switch. In `challenge`,
only a rate limit during the initial proposal can trigger a retry.
A retry uses what remains of the original time budget.
CLI flags override config values. If `--backend` switches providers, Kantei
uses the new backend's defaults for any model settings not passed on the CLI.
Without a configured backend, Kantei defaults to OpenAI. Both backends
use the `default` service tier unless configured. To request priority
service, pass `--service-tier fast`.
Pass `-p <name>` / `--profile <name>` (or set `[inference].profile`) to
select a harness profile: `${CODEX_HOME:-~/.codex}/<name>.config.toml` on
OpenAI (including custom `[model_providers.<provider>]` `base_url`,
`experimental_bearer_token`, `auth` command, `env_key`, `model`, and
`model_reasoning_effort`) or
`${CLAUDE_CONFIG_DIR:-~/.claude}/<name>.settings.json`
on Claude (`env` credentials, `ANTHROPIC_BASE_URL`, `ANTHROPIC_MODEL`,
`model`, and `effortLevel`). When no profile or model is set by CLI or
`.kantei.toml`, Kantei reads `.model` from
`${CODEX_HOME:-~/.codex}/config.toml` (OpenAI) or
`${CLAUDE_CONFIG_DIR:-~/.claude}/settings.json` (Claude), falling back to
`gpt-6.3-astra` (`medium` effort) on OpenAI or `opus` (`high` effort) on Claude.

See the [CLI contract](docs/CONTRACT-cli-and-output.md#repository-inference-defaults)
for config lookup rules. Other optional sections include the following.

```toml
[instructions]
enabled = true
files = ["AGENTS.md", "CLAUDE.md"]
max_bytes = 16384

[diff]
exclude_globs = ["**/generated/**"]
max_shard_bytes = 65536
max_truncated_prod_files = 4

[kagami]
min_confidence = "resolved"
cross_lang_similar = false
min_similarity = 0.85

[budgets]
max_critic_steps = 24
max_xbound_steps = 36
timeout_secs = 420
```

## Limits & Side Effects

- **Git snapshots leave the checkout and index unchanged.** With
  `--staged` or `--working-tree`, `plan`, `evidence`, `challenge` and
  `run` create unreferenced Git objects using a temporary index. Git
  applies its usual clean filters when staging working files.
- **Stage cache:** Completed reviewer results can be reused for identical
  inputs under `$XDG_CACHE_HOME/kantei/stages` (default
  `~/.cache/kantei/stages`). Use `--no-cache` to bypass it.
  `intent` and `challenge` do not use these checkpoints.
- **Review budget:** `--timeout-secs` starts after sharding and Kagami
  analysis. Blocking critics get the first inference slots. Falsifiers
  use the remaining review time. If model context runs low after a lookup,
  a reviewer can restart once with the pinned inputs, recent evidence
  excerpts and open questions. This does not extend its time or turn
  budget. If the original input alone is too large, split the review.
- **Not a style linter or auto-merger:** Formatting, lint rules and merge
  decisions stay outside the LLM review stages.

## Development Workflow

Run `just check kantei` to verify the runtime bundle, TypeScript and
Rust. See the [workspace guide](../CONTRIBUTING.md) for the Bun pin and instructions
for rebuilding the embedded runtime.

## Documentation

- [SPEC-0001: Product & Architecture](docs/SPEC-0001-product-and-architecture.md)
- [SPEC-0002: Approach Challenger Pipeline](docs/SPEC-0002-approach-challenger.md)
- [SPEC-0003: `kantei doctor`](docs/SPEC-0003-doctor-and-browser-ui.md)
- [CONTRACT: CLI & Output Schema](docs/CONTRACT-cli-and-output.md)
- [ADR-0001: Critic/Falsifier Model Routing & Independence](docs/ADR-0001-critic-falsifier-routing.md)
- [ADR-0004: Read-only review](docs/ADR-0004-read-only-review-cutover.md)
- [ADR-0003: Rust Core + TypeScript Inference Sidecar with Read-Only Code Mode](docs/ADR-0003-runtime-split-and-code-mode.md)
- [BENCHMARK: Golden Calibration Suite (v0.1)](docs/BENCHMARK-golden-suite.md)
- [INVESTIGATION: Mekugi Devin Findings Audit](docs/INVESTIGATION-mekugi-devin-findings.md)
- [INVESTIGATION: Open Questions](docs/INVESTIGATION-open-questions.md)

## License

Licensed under the [MIT License](../LICENSE).
