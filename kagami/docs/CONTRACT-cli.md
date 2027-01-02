# CONTRACT: CLI Interface

## Global Flags

Use `kagami [OPTIONS] COMMAND` from one checkout. The four analyses
accept global options before or after the command. `kagami hook` takes
its inputs and output protocol from the [agent event](#agent-hook).

- `--root <dir>`: Repository root (default: current directory).
- `--path <path-or-glob>...`: Repeat the flag or pass several paths.
  Both `--path a --path b` and `--path a b` work. Existing paths with
  glob characters such as `[id]` routes match literally. To avoid
  consuming a positional target, put the paths before the command or
  after the target, or use `--path=value` or `--` to separate them.
- `--no-cache`: Bypass incremental caches.
- `--cache-dir <dir>`: Override the cache base. Otherwise Kagami uses
  `$KAGAMI_CACHE_DIR`, `$XDG_CACHE_HOME/kagami` or `$HOME/.cache/kagami`.
  Linked checkouts share per-file extracts under their Git common
  identity. The default cache lives outside the checkout.
- `--format <md|json>`: Markdown by default. Definition spans use
  `file:line` or `file:start-end`. Use sites have their own lines.
  Locations are one-based. JSON goes to stdout, diagnostics to stderr.

### Scope and coverage

`--path` has different meanings depending on the question:

| Command | What the paths select |
| --- | --- |
| `blast-radius` | Files to index. Prefer `--focus` for display only. |
| `dead` | Findings, not the set of possible callers. |
| `similar` | At least one endpoint, or the destination for reuse. |
| `leftovers` | Changed causes, not where consequences may appear. |

A path or target file inside a nested Git checkout below `--root`
selects its graph, configuration, allowlist and cache. Output paths
are relative to the selected checkout. A Git file is a boundary, as
in a submodule or linked worktree. A Git directory needs `HEAD` and
either both `objects` and `refs` or a `commondir` file. An empty
`.git` directory leaves the surrounding checkout in control.

Targets spanning roots fail. Run separate commands with `--root` for
each checkout. For mixed path filters Kagami suggests commands for the
relevant roots. A single blast target belongs to just one such root.

A capped view is not a partial analysis. Use `--limit 0` for all rows
and sites. Skipped files or recovered syntax can affect even an empty
result. Blast and dead JSON include `skipped` and `recovered` (first
recovery line per file); raw similarity keeps its JSON array and sends
coverage notices to stderr. Reuse and revision reports have their own
coverage fields below. Exact, resolved and heuristic graph edges are
not by themselves proof of a newly broken use.

## Commands

### 1. `kagami blast-radius <file_path> [symbol]`

Start with a file relative to the root or an absolute path inside it.
Omit the symbol for all definitions in a code file (`<file>`) or the
Markdown document (`<doc>`). Use an exact name, `Type.Method`,
`Type::method`, or a code name with `@line` for its definition's start
line. Markdown also accepts heading text or a quoted `'#slug'`.
Ambiguous names return candidates with locations. Substrings can yield
suggestions but cannot select a definition.

To reuse an index, replace the positional arguments with repeated
`--target <FILE> [SYMBOL]` options. For example:

```sh
kagami blast-radius --target kagami/src/config.rs parse_allowlist \
  --target kagami/src/config.rs load_allowlist --direction callers
```

- `--focus <path-or-glob>...` filters displayed paths after discovery.
  Put it after the target. The report counts hidden impacts, direct
  consumers, siblings and unresolved sites. The expansion removes
  `--focus`, not an explicit `--path` index restriction.
- `--depth <N>` defaults to 3 hops; 0 is unbounded.
- `--direction <callers|callees|both>` defaults to `both`.
- `--no-cross-lang` disables cross-language bridges, including Markdown
  to code. `--include-env` enables environment key bridges.
- `--no-tests` or `--no-docs` omit tests or Markdown results.
- `--limit <N>` defaults to 12 Markdown rows per target. The first
  view groups repeated sites and peers and limits possible callers.
  Zero shows every row and site. JSON ignores this display limit.

Direct consumers include use-site lines, relation and audience. A
callback, registration or file link is not necessarily a call.
Unresolved receivers are not counted as consumers. Indirect callers
show a route through a direct consumer, with the weakest confidence
on that path. Siblings are peers with shared evidence, such as another
variant, implementation, registry handler or paired codec.

Positional JSON is an object. Alongside `target` and `impacts`, use
`consumers`, `indirect`, `siblings`, `unresolved` and the counts
`outside_focus`, `consumers_outside_focus`, `siblings_outside_focus`
and `unresolved_outside_focus`. With `--path` the CLI also warns on
stderr about scope. Batch JSON is an ordered array of reports or
`{file, symbol, error}` objects. A failed lookup exits 2 but preserves
successful batch results. A successful lookup exits 0.

For example, if Rust embeds a JavaScript file with
`concat!("prefix", include_str!("utils.js"))`, run
`kagami blast-radius src/utils.js --direction callers` to find the
enclosing Rust items. The JSON report marks each owner with
`edge_kind: "imports"`, `confidence: "exact"`, and
`via_bridge: "FileRef:src/utils.js"`. A symbol query in that file shows
the same file dependency. In the other direction, the file itself is the
callee. The include alone gives no evidence of calls to its functions.

This works for `include!`, `include_str!`, and `include_bytes!` with one
plain or raw string literal. Use forward slashes and a path relative to
the Rust source file. Both files must be indexed within the selected
scope. For code targets, the include must belong to an indexed Rust item.
For example, an anonymous `const _` produces no caller. Computed paths,
escapes, and arbitrary binary assets are skipped.
Kagami matches macro names syntactically without expanding them.
Embedded Markdown still links to the document and can keep it live.

When `--path` filters files and the effective analysis root is a Git
checkout root, `blast-radius` uses shared per-file extracts. It leaves
the checkout's `cache.bin` and graph snapshot untouched.
If the analysis root is a subdirectory without its own `.git` or is
outside Git, scoped queries reuse extracts in `cache.bin`. Selecting an
entire nested checkout still allows snapshot reuse.

Go calls through inline interface assertions appear as heuristic
`interface_call` edges. These show possible callers, not proof of
liveness. For `dead`, both the caller and the receiver must be live.

### 2. `kagami dead`

Audit one snapshot without Git or session history. The default report
covers production code. Markdown references cannot keep code live.
Review public APIs and external or dynamic entry points before deleting
anything. Their qualifications can extend to dependent helpers.

Unreachable cycles appear once with members and internal edges.
Possible orphan files require no known owner, such as an import,
embed or registration; these hints cover Rust, Go and JavaScript or
TypeScript. Branch hints in live functions require local evidence,
such as a literal false condition or the same stable guard immediately
after a returning branch. Neither hint follows from caller counts alone.

JSON retains individual `symbols` and counts. `cycles` groups members,
`details` includes test paths and exposure, and `orphan_files` and
`branches` are separate hints. A cycle counts as one Markdown finding,
not one symbol. `--limit <N>` defaults to 100 Markdown findings; JSON
includes all findings. Long test paths in either audit keep the test
site and three callers nearest the target. `test_path_omitted` counts
intermediate hops skipped after the test. Use `--explain` for every hop.

With `--explain <FILE> <SYMBOL>`, inspect one symbol using the same
whole-project reachability analysis. Use an exact name, a qualified
name, `name@line` or a Markdown `<doc>`, `#slug` or heading.
File paths use the same checkout selection as
`blast-radius`. Missing and ambiguous targets exit 2 with a diagnostic on
stderr. A successful explanation exits 0 for each of the outcomes below.

- **Live** shows one deterministic proof from a root. Roots include
  entrypoints, allowlisted symbols, generated code, virtual symbols and
  tests under `--scope all`. References include the source location,
  confidence and any cross-language bridge. Synthetic steps identify
  Go build-tag siblings, Markdown document/section propagation and the
  live receiver and interface required by an implementation.
- **Dead** gives `unreferenced` or `unreachable_cluster` and the
  confidence of the finding. An unreachable dynamic candidate and its
  unreachable dependencies are `Heuristic`, even when the dependency
  itself has no dynamic callers in the source. Check the upstream
  entrypoint before removing an entire cluster.
- **Excluded** identifies production-scope tests or the rule that hides
  an unreachable symbol. Report filters do not remove paths to live
  symbols. The proof is complete regardless of `--limit`.

JSON includes `target`, `scope` and `status` (`live`, `dead` or `excluded`).
Live explanations list `steps` in dependency order. Each contains a
`symbol` and a `via` value. Root steps include a `reason`. The `from`,
`receiver` and `interface` fields refer to earlier steps, numbered from 1.
Edge steps include `edge_kind`, `file`, `line`, `confidence`, `cross_lang`
and `via_bridge`. Dead and excluded explanations include `reason`. Dead
explanations also include `confidence`. The optional `detail` can show
a test-only path and public exposure even under production scope.

The following options apply to `dead`:

- `--scope <prod|all>`: `prod` excludes test callers by default.
  `all` adds tests as live roots and can **reduce** the dead set.
- `--lang <list>`: Report selected languages. With no explicit
  `--kinds`, `--lang md` selects docs; mixing Markdown and code selects
  all kinds in the requested languages.
- `--allowlist <path>`: Override `[dead].allowlist` or the default
  `.deadcode-allowlist`. An explicit relative path that exists under
  the original `--root` takes precedence over the nested checkout.
  Rules can name a symbol, a qualified symbol, a file or `file:name`.
- `--no-clusters` hides `unreachable_cluster` findings. An explanation for
  such a symbol reports `excluded` with reason `no_clusters`.
- `--min-confidence <heuristic|resolved|exact>` defaults to `heuristic`.
  Use `resolved` to exclude dynamic candidates and their unreachable
  dependencies. Use `exact` for exact findings, such as broken Markdown
  links and anchors.
- `--kinds <callables|types|docs|code|all>`: `code` includes callables
  and types. Callables include functions, methods, recipes and
  components. Types include type and value declarations. Docs include
  orphaned Markdown documents, `broken_link`, `broken_anchor` and
  `stale_ref` findings. `all` combines these categories.

### 3. `kagami similar`

Without `--reuse`, compare structural pairs of functions, recipes,
Markdown prose and fenced code. JSON is an array of pairs with scores
and definition spans (`span_a`, `span_b`). A perfect score can mean
the same structure with different responsibilities.

- `--lang <list>` restricts compared languages. As for `dead`, use
  comma-separated names: `go,rust,ts,js,svelte,just,sh,md,php,swift`
  or `json-schema`. Unknown names exit 2.
- `--no-docs` excludes Markdown prose and fences. `--no-tests` excludes
  test functions and configured test paths as candidates.
- `--min-similarity <0.0-1.0>`: Minimum score (default: 0.85).
- `--min-nodes <N>`: Minimum canonical IR nodes per function, or
  corresponding normalized tokens or shingles for Markdown (default: 12).
- `--cross-lang`: Compare functions across languages and fenced code
  against source. The default compares within languages and Markdown
  against Markdown. This flag conflicts with `--reuse`.
- `--strict-literals`: Keep literal values instead of classifying
  literals and normalizing volatile values such as dates or URLs.
- `--limit <N>`: Cap both formats at 100 pairs by default, or 8 groups
  for `--reuse`. Zero disables the cap.

#### Reuse

`--reuse` searches compatible code across the checkout. A path is a
destination, not a guess about intent. Markdown and JSON schemas are
not code destinations. With `--no-tests`, test callers can still give
evidence about a production helper.

- Repeat `--uses <NAME>` to require all named operations, identifiers
  or types, for example `--uses strings.Fields --uses strings.Join`.
  A single definition is enough for this lookup. Calls in string
  interpolations count; words in the literal text do not.
  Use a dotted path such as `ctx.words.insert` to find a call on a
  specific field, even across lines. In Rust, `words.insert` also
  matches this call. Separate `--uses words --uses insert` terms can
  match unrelated operations in the same helper.
- Omit `--uses` to compare existing implementations and local closures
  in the destination with one another and with other code. Short matches
  preserve operations, literals and control flow without lowering the
  raw IR threshold. Resolved types, fields and calls distinguish
  same-named dependencies. Unresolved local types in Go, Rust and
  TypeScript can still give a syntax match within the same scope.
  Larger typed candidates can include structural neighbors, with
  strict literals and differences to inspect.
- `--draft <FILE>` overlays stdin as the **complete** file at that path,
  including a prospective new file. It never saves the draft to the
  checkout. The file must be within any supplied `--path` filter and
  determines access. Supply the same stdin when expanding a draft.

JSON includes `total` before the cap and `groups` with `candidate`,
`also` and `basis`. Check access, signature, operation sites, test
callers, and qualifications about missing types or receiver context.
`inaccessible`, `unlinked_module`, `skipped` and `incomplete` describe
limitations. No match is not proof that no reusable helper exists.

### 4. `kagami leftovers`

Run at a Git checkout root. The default compares `HEAD` directly with
the worktree, including staged and unstaged results and non-ignored
untracked sources. `--base <rev>` changes the starting commit.
`--head <rev>` selects a commit instead of the worktree. Revisions are
pinned before reading sources; Kagami neither checks them out nor
computes a merge base. Each side uses its own configuration and
allowlist. Keep the allowlist inside the checkout: a comparison cannot
use an external list. A missing baseline is not an empty tree.

The comparison follows changed definitions, bindings, registrations and
live roots in both directions. A removed export can leave a caller in
another file. Removing a caller or allowlist rule can strand a helper
or cycle. Newly unreachable definitions and new branch hints are in
scope; unchanged debt is not. Moves, renames and surviving exports use
source and binding evidence, not line numbers alone.

Removed names and known aliases are also checked as whole identifiers
in [string literals](ADR-0008-leftovers.md#example-a-symbol-disappears-but-its-name-survives-in-strings), even without a call edge. Tests, documents,
fixtures and configuration can supply evidence. Examples of eligible
inputs include TOML, JSON, YAML, snapshots, text files and
`.env.example`. Regular UTF-8 files up to 16 MiB are supported. Symlinks
and Git links are excluded and counted. Explicitly selecting one can
make the comparison partial.

- **Verified**: source evidence establishes the break, such as a static
  script import of a missing export or a newly broken document link.
- **Inferred**: inspect intent, for example a surviving literal, a
  former caller or a newly disconnected helper.
- **Unresolved**: competing definitions or insufficient binding evidence.
  Common ambiguous names are summarized, not treated as proven defects.

JSON includes `base`, `head`, `paths`, `coverage`, `gaps`,
`excluded_nonregular` and `groups`. Each group has a `cause` and
`sites` with evidence, kind, file, line, test status and reason. A text
match can be `exact` or a `mention`. `--limit <N>` caps Markdown at 12
sites by default. The suggested expansion prioritizes sites to inspect;
`--limit 0` and JSON include all unresolved matches.

A `complete` comparison finished within the selected inputs and supported
constructs. A `partial` comparison includes whatever evidence is available
and lists gaps. Both exit 0 even with findings. `unavailable` exits 2;
check the root, revisions and configuration. Never treat gaps as proof
that no leftovers exist.

### Agent hook

`kagami hook` reads one JSON event from stdin. Register the
[existing events](../README.md#check-an-agents-edits). The hook does not run
`blast-radius` or reuse searches before edits.

For Antigravity CLI, use `conversationId`, `hookEventName` and an
absolute `cwd` or workspace path. Register `SessionStart`, `PostToolUse`
and `Stop`. Successful `edit_file` and `write_file` events record paths
from `toolCall.args.Path` in private per-conversation state. A normal
`NO_TOOL_CALL` stop checks them. Failed tools, cancelled stops and
command text do not establish ownership.

For Codex and Claude Code, the hook needs a nonempty
`session_id`, absolute `cwd`, `hook_event_name`, and a JSONL
`transcript_path` for edit attribution. Use Git checkouts.

- `SessionStart` captures the current checkout asynchronously. Sources
  `startup` and `clear` reset the comparison. Resume, compaction and
  `CwdChanged` preserve existing baselines and record directory visits.
  Use `kagami hook --wait` on startup and directory changes to finish
  capture before editing. Otherwise early edits can enter the baseline.
- `PostToolUse` checks tracked primary checkouts (`.git` directory, not
  linked worktrees) whose `HEAD` moved since their saved baseline, and
  exits without scanning when no primary `HEAD` changed. It runs the same
  comparison as `Stop` for moved checkouts and advances their baselines
  without dropping visit history for other roots.
- `Stop` reads completed patch, file change, change receipt and successful
  editor tool events since the last check. It matches them to Git changes,
  including fast-forward and merge commits, across edited checkouts.
  Shell commands alone do not count. Available receipt ranges narrow
  Kagami matches. Togi uses files, or the whole build when no source
  or story is known. For a newly discovered checkout, Kagami requires
  additions. A removed worktree needs a previously observed blob.
- Stop compares `dead` and `similar --no-tests` with per-session,
  per-root baselines. New findings on edited code can interrupt once.
  A tool version change seeds a new baseline.
- `leftovers` compares the prior source capture to current files, not
  necessarily to `HEAD`. A completed edit must own the cause, not every
  surviving site. Only verified new breaks with a complete comparison
  and clear attribution can interrupt. Inferred sites are advisory;
  ambiguous matches are omitted. The short report can point to a saved
  full report for the same capture.
- Interruption uses JSON `decision: "block"` with a `reason`, or
  `decision: "continue"` on Antigravity CLI. Standalone advice uses
  `systemMessage` on Codex and Claude Code and stderr on Antigravity CLI.
  Clients may not surface stderr. With no feedback stdout stays empty.
  These outcomes exit zero.
- Successful comparisons advance the baseline. Partial comparisons
  retain the last good capture and pending edits for retry. Repeated
  unchanged notices are suppressed. A missing initial capture, early
  edits or a reset transcript can limit attribution; the hook cannot
  reconstruct changes before the first good capture.
- Private state, including compressed source facts and expanded reports,
  lives in `$XDG_STATE_HOME/baseline-gate` or
  `~/.local/state/baseline-gate`, separate from the analysis cache.
  Startup and clear prune state older than seven days.

For a trusted UI checkout, opt in with
`git config --local baseline.togiBuild dist`. Use a relative build
directory inside the checkout. Build before startup and rebuild before
Stop. The hook never builds. Togi executes the build's JavaScript and
needs `togi` and GNU `timeout` on PATH. Disable it with
`git config --local --unset baseline.togiBuild`.
