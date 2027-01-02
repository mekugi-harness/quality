# kagami

Before changing a definition, find its callers with `blast-radius`.
Before writing a helper, look for an existing one with `similar --reuse`.
After an edit, use `leftovers` to check for broken references and stranded
code, even in files you didn't touch. Use `dead` for a project-wide audit.

Kagami runs offline. The CLI can compare Git revisions; the Rust library
analyzes a single snapshot without Git.

Supports Go, Rust, JavaScript/TypeScript (including JSX/TSX), Svelte, PHP,
Swift, `justfile`, Bash/POSIX shell scripts, and Markdown (`.md`/`.markdown`).

PHP (`.php`, `.phtml`) and Swift (`.swift`) are parsed offline, including in
the in-memory library. PHP follows namespaced functions, imports, and calls
through known receiver types. Swift understands types, protocols, extensions,
and SwiftPM source/test modules. Both lower function bodies to the shared
similarity IR. Dynamic PHP calls and unknown receiver methods are not guessed;
Swift overload candidates are heuristic, not compiler type-checking.

## Installation

[Install the Quality release](../README.md#install) for all three Linux commands, or
build just `kagami` with stable Rust:

```sh
cargo install --locked --git https://github.com/mekugi-harness/quality kagami
```

From a local checkout, run `just install kagami` at the workspace root.
Check `kagami --help` for the commands in your build. If a release
doesn't include a command below yet, build from source.

## Quickstart

Run the file examples from the Quality workspace root. The default output
is Markdown. Use `--format json` for automation and check coverage before
treating an empty result as an answer.

### Blast Radius

For example, which code handles the `leftovers` command? Ask about its
enum variant, not every reference to the file:

```sh
kagami blast-radius kagami/src/main.rs Commands::Leftovers \
  --direction callers --depth 1
```

Look for the pattern matches in `main`. The other command variants are
**siblings**, not callers. A document linking to the file does not
establish a dependency on the variant. Possible callers and unresolved
receivers need inspection.

Omit the symbol for a file, use a heading for a Markdown section, or
repeat `--target` to ask several questions in one checkout:

```sh
kagami blast-radius kagami/src/graph/blast.rs --direction callers
kagami blast-radius kagami/docs/CONTRACT-cli.md '#commands'
kagami blast-radius --target kagami/src/main.rs Commands::Similar \
  --target kagami/src/main.rs Commands::Dead --focus kagami/src
```

Use **`--focus`** to narrow the display without missing callers elsewhere.
**`--path` restricts the index** for this command. If a name is ambiguous,
use the reported qualified name or `name@line` to select a definition.

### Dead-Code Reachability

Find unreferenced symbols, unreachable cycles, possible orphan files and
redundant branches. The audit starts at known entry points, including
allowlisted roots. It needs no Git history or prior run.

```bash
kagami dead
kagami dead --scope all --lang rust,go
kagami dead --kinds types --min-confidence resolved
kagami dead --lang md                    # auto-enables --kinds docs
kagami dead --kinds all --no-clusters --format json
```

To see why a symbol is live, unreachable or excluded, give its file and
exact name. Compare the production view with one that adds test roots:

```sh
kagami dead --explain kagami/src/ir/similar.rs find_similar
kagami dead --scope all --explain kagami/src/ir/similar.rs find_similar
```

Here `find_similar` is a public API. The first command shows no production
caller but points to a test. The second traces a live path from that test.
External callers can still exist. Check these paths before removing code.

### Structural Similarity

Before writing a renderer, look for code that already uses the desired
operation. This works even if there isn't a second implementation yet.

```sh
kagami similar --reuse --path kagami/src \
  --uses serde_json::to_string_pretty
```

Inspect the signature, operation site and callers of `render_similar`,
including its test. Repeat `--uses` to require several operations. The
destination controls access, not where Kagami looks for implementations.

Without `--uses`, compare existing helpers and local closures, including
small ones. To try a draft, supply the **whole file** on stdin instead of
a patch. This example feeds the checked-out file; substitute your draft.

```sh
kagami similar --reuse --path kagami/src
kagami similar --reuse --draft kagami/src/output.rs < kagami/src/output.rs
```

For raw structural pairs, including Markdown prose and fenced code,
omit `--reuse`. A high score describes shape, not shared responsibility.

```sh
kagami similar --path kagami/src --limit 2
kagami similar --cross-lang --strict-literals --no-docs --format json
```

### Leftovers after a change

From a Git checkout root, compare `HEAD` with the current files, including
eligible untracked sources. Use `--base` to change the starting revision.
Add `--head` to compare two commits without using local edits.

```sh
kagami leftovers
kagami leftovers --path kagami/src/config.rs
kagami leftovers --base HEAD~1 --head HEAD
```

Here `--path` picks the **cause**, not where to look for consequences.
For example, removing an export can leave both a
[broken menu lookup and a string-only tip](docs/ADR-0008-leftovers.md#example-a-symbol-disappears-but-its-name-survives-in-strings).
A verified lookup identifies a broken use. An inferred name in prose
needs review. Removing a caller or an allowlist root can instead strand
helpers elsewhere. Old unreachable code stays in `dead`.

Use `--limit 0` for all sites, including unresolved matches. A partial
comparison lists gaps. If the baseline is unavailable, check the Git root
and revision; Kagami won't substitute an empty tree.

### Check an agent's edits

Add `kagami hook` as a command hook for `SessionStart`, `PostToolUse`
(on shell tools) and `Stop` in Codex or Claude Code. If your client
sends `CwdChanged`, register that event too. `PostToolUse` checks
primary checkouts immediately when `HEAD` moves and exits without
scanning otherwise. Merge this example into your hook settings, keeping any
existing entries. Make sure the client can find `git` and `kagami` on
its PATH, approve the command if prompted, and start a new session.

```json
{
  "hooks": {
    "SessionStart": [
      {"hooks": [{"type": "command", "command": "kagami hook --wait",
                  "timeout": 300}]}
    ],
    "PostToolUse": [
      {"matcher": "^(Bash|exec_command)$",
       "hooks": [{"type": "command", "command": "kagami hook",
                  "timeout": 300}]}
    ],
    "Stop": [
      {"hooks": [{"type": "command", "command": "kagami hook",
                  "timeout": 300}]}
    ]
  }
}
```

For Antigravity CLI, add a named group to `~/.gemini/config/hooks.json`
instead. The editor hook records completed edits so Kagami can check
them even if the transcript is incomplete.

```json
{
  "kagami": {
    "SessionStart": [
      {"type": "command", "command": "kagami hook --wait", "timeout": 300}
    ],
    "PostToolUse": [
      {"matcher": "^(edit_file|write_file)$", "hooks": [
        {"type": "command", "command": "kagami hook", "timeout": 10}
      ]}
    ],
    "Stop": [
      {"type": "command", "command": "kagami hook", "timeout": 300}
    ]
  }
}
```

Startup captures a baseline. Omit `--wait` for background capture, but
edits made before capture finishes may be missed. Stop checks completed
edits for new dead symbols, similar pairs and leftovers. Only the
**cause** of a leftover must be in the edit; a broken caller can be in
an untouched file.

An attributed, verified leftover can interrupt completion once if the
comparison is complete. Inferred matches are advisory. Antigravity CLI
gets standalone advice on stderr, which the client may not display.
Missing edit receipts cannot establish ownership. No read or pre-write
hook is needed. See the [hook contract](docs/CONTRACT-cli.md#agent-hook) for state, retries and Togi checks.

### As a Rust Library

Depend on `kagami` with `default-features = false` to omit CLI-only
dependencies and index in-memory sources (such as pinned git commits) without
filesystem reads or `.kagami/` cache writes:

```toml
[dependencies.kagami]
git = "https://github.com/mekugi-harness/quality"
default-features = false
```

For example, index a Rust module and check that it defines `greet`:

```rust
use kagami::graph::{CodeGraph, SourceBuildOptions};

fn main() {
    let files = [("src/lib.rs", "pub fn greet() {}")];
    let graph = CodeGraph::build_from_sources(
        &files, &SourceBuildOptions::default(),
    ).unwrap();
    assert!(graph.symbols.values().any(|s| s.name == "greet"));
}
```

Use `CodeGraph::build_from_sources` with `SourceBuildOptions` (supporting
in-memory `Cargo.toml` manifests, `go.mod` files, `MarkdownConfig`, virtual
`known_paths`, `test_paths`, cooperative `&AtomicBool` cancellation, and
per-parse `parse_timeout_micros`). Run `analyze_blast_radius`, `analyze_dead`
(with `DeadOptions::exact_paths`), and `find_similar_all_cancellable` (with
`SimilarOptions::focus_paths`) against a shared `Arc<CodeGraph>`.

For evidence at individual use sites, build a
`kagami::cache::QuerySnapshot` with `from_indexed_sources`. Pass it to
`graph::impact::ImpactIndex` for multiple queries or call `audit` for
reachability details. For implementation searches, build a
`graph::SourceIndex` with `from_sources` and call `reuse`. This keeps the
indexed Cargo and Go dependencies with the graph, available via `graph()`.
Provide the matching code to these operations. Git comparison and agent
state belong to the CLI.

For source-local facts such as branch locations and type declarations,
use `CodeGraph::build_from_sources_with_syntax`. Its callback can call
`syntax.visit` on selected files and return `None` for the rest.
It returns the graph and a map of results by path without a second
parse. The callback runs on parallel workers for whole UTF-8 trees,
not snippets, Markdown, Just, Svelte or JSON.

### Common Global Flags

- `--root <dir>`: Repository root (default: `.`).
- `--path <path-or-glob>`: Repeat to select the index for `blast-radius`,
  causes for `leftovers`, or results for `dead` and `similar`. Existing
  paths such as `[id]` routes match literally. A path inside a nested Git
  checkout selects that checkout's root, configuration and caches. Run
  separate queries for separate checkouts.
- `--no-cache`: Bypass the externalized zstd-compressed incremental caches
  (`cache.bin`, `manifest.bin`, `graph.bin`, `ir_sig.bin`, `ir_manifest.bin`).
- `--cache-dir <dir>`: Override the external cache base directory (default:
  `$KAGAMI_CACHE_DIR`, `$XDG_CACHE_HOME/kagami`, or `$HOME/.cache/kagami`).
  Linked and disposable git worktrees reuse the repository's `shared/`
  content-addressed extracts directly without creating per-worktree
  `checkouts/` caches. Kagami also prunes caches for deleted repos, stale
  parser versions, entries unused for 14 days, and least-recently-used
  entries above its size budgets (512 MiB for `checkouts/`, 256 MiB for
  `shared/`).
- `--format <md|json>`: Output format (default: `md`). Reports distinguish
  definition spans from sites to inspect. Use `--limit 0` on an analysis
  to expand clipped results.

See [CLI Contract](docs/CONTRACT-cli.md) for the complete flag reference and
exit codes.

## Configuration

### `.kagami.toml`

Place a `.kagami.toml` file at your repository root (see
[`.kagami.toml.example`](.kagami.toml.example)):

```toml
ignore = [
  "vendor/**",
  "dist/**",
  "**/generated/**",
]
test_paths = ["**/fixtures/**"]

[dead]
allowlist = ".deadcode-allowlist"

[markdown]
roots = ["README.md", "docs/README.md", "docs/index.md"]
frontmatter_ref_keys = ["covers", "files", "symbols", "related", "supersedes"]
ignore_fence_tags = ["ignore", "pseudo", "text"]
```

### `.deadcode-allowlist`

`kagami dead` automatically loads `.deadcode-allowlist` at the repository root
(or the path configured via `[dead].allowlist` or `--allowlist <path>`).
Use a checkout-relative config path for `leftovers`. Each non-empty,
non-`#` line treats matching symbols as live roots:

```text
# Match by bare name, qualified name, file or relative_file:symbol_name
init_plugin
Server::health_check
src/hooks.rs:register_hooks
```

## Development Workflow

Run `just check kagami` to check the CLI and library, or
`just self-check` to analyze this checkout. See the
[workspace guide](../CONTRIBUTING.md) for build and profiling commands.

## Documentation

- [Architecture Spec](docs/SPEC-0001-architecture.md)
- [CLI Contract](docs/CONTRACT-cli.md)
- [Canonical IR Contract](docs/CONTRACT-ir.md)
- [ADR-0001: Polyglot Graph & Indexing](docs/ADR-0001-polyglot-graph-and-indexing.md)
- [ADR-0002: Cross-Language Bridges](docs/ADR-0002-cross-language-bridges.md)
- [ADR-0003: Canonical IR & Similarity](docs/ADR-0003-canonical-ir-and-similarity.md)
- [ADR-0004: Deterministic Markdown Support](docs/ADR-0004-markdown-support.md)
- [ADR-0005: Blast radius before edits](docs/ADR-0005-blast-radius.md)
- [ADR-0006: Project-wide dead-code audits](docs/ADR-0006-dead.md)
- [ADR-0007: Reusable helpers and similarity](docs/ADR-0007-similar.md)
- [ADR-0008: Leftovers after a change](docs/ADR-0008-leftovers.md)
- [ADR-0009: Agent workflow and evidence](docs/ADR-0009-agent-workflow.md) (Stop implemented,
  pre-edit hooks deferred)

## License

Licensed under the [MIT License](../LICENSE).
