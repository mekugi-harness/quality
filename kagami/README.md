# kagami

Polyglot static analysis CLI and Rust library for **cross-language blast
radius**, **dead-code reachability**, and **canonical-IR structural
similarity**.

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

## Quickstart

Run the file examples from the Quality workspace root.

### Blast Radius

Trace direct and transitive callers, callees, cross-language bridges, and
referencing Markdown documents for a symbol (or Markdown document/heading):

```bash
kagami blast-radius kagami/src/main.rs main
kagami blast-radius kagami/src/graph/blast.rs --direction callers
kagami blast-radius kagami/src/graph/blast.rs analyze_blast_radius \
  --depth 2 --direction callers
kagami blast-radius kagami/src/main.rs main --no-tests --no-docs --format json
kagami blast-radius kagami/docs/CONTRACT-cli.md
kagami blast-radius kagami/docs/CONTRACT-cli.md '#commands'
```

### Dead-Code Reachability

Find unreferenced symbols, unreachable call cycles, and Markdown doc issues
(orphaned documents, broken links/anchors, and stale code references) via
root-seeded reachability:

```bash
kagami dead
kagami dead --scope all --lang rust,go
kagami dead --kinds types --min-confidence resolved
kagami dead --lang md                    # auto-enables --kinds docs
kagami dead --kinds all --no-clusters --format json
```

To check why a symbol is missing from the dead list, give its file and
exact name. For example, run this in the Quality workspace.

```bash
kagami dead --explain kagami/src/main.rs normalize_cli_args
```

The report traces `main` → `normalize_cli_args` and shows the call site
and confidence. For unreachable symbols, it gives the dead-code finding
or explains which filter hid it. Compare with `--scope all` to see whether
tests keep a symbol live. Use `--format json` for structured evidence.

### Structural Similarity

Find structurally equivalent or near-duplicate functions, recipes, Markdown
prose sections, and fenced code blocks via canonical IR lowering and
normalized text hashing:

```bash
kagami similar
kagami similar --min-similarity 0.85 --min-nodes 12
kagami similar --path src/changed.rs     # indexes full repo, focuses pairs
kagami similar --cross-lang --strict-literals --no-docs --format json
```

### Check an agent's edits

Add `kagami hook` as a command hook for `SessionStart` and `Stop` in
Codex or Claude Code. If your client sends `CwdChanged`, register that
event too. Merge this example into your hook settings, keeping any
existing entries. Make sure the client can find `git` and `kagami` on
its PATH, approve the command if prompted, and start a new session.

```json
{
  "hooks": {
    "SessionStart": [
      {"hooks": [{"type": "command", "command": "kagami hook --wait",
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
edits made before it finishes may be missed. Stop reports new dead
symbols and similar pairs in code the agent edited, not every change
in the checkout. A finding blocks once. Fix it, or stop again without
editing if intentional. Missing edit receipts cannot establish ownership.
See the [hook contract](docs/CONTRACT-cli.md#agent-hook) for state, limits and optional Togi checks.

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

For source-local facts such as branch locations and type declarations,
use `CodeGraph::build_from_sources_with_syntax`. Its callback can call
`syntax.visit` on selected files and return `None` for the rest.
It returns the graph and a map of results by path without a second
parse. The callback runs on parallel workers for whole UTF-8 trees,
not snippets, Markdown, Just, Svelte or JSON.

### Common Global Flags

- `--root <dir>`: Repository root (default: `.`).
- `--path <path-or-glob>`: Repeatable relative path or glob filter restricting
  reported results (or indexed scope for `blast-radius`). Literal paths with
  glob metacharacters (such as `[id]` routes) match literally when present;
  `dead` and `similar` index the full repository and post-filter results. When
  `--path` (or `blast-radius <file_path>`) targets a nested git worktree or
  submodule under `--root` (including gitignored worktrees or submodules under
  `vendor/` / `third_party/`), `kagami` automatically re-roots analysis,
  configuration, allowlists, and per-checkout cache to that worktree/submodule
  and rebases output paths relative to it. Combining targets across multiple
  git roots exits with an error.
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
- `--format <md|json>`: Output format (default: `md`). Markdown locations use
  `file:start-end` for multiline symbols and `file:line` for single-line
  symbols; JSON output includes `span` (`span_a`/`span_b` for `similar`).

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
(or the path configured via `[dead].allowlist` or `--allowlist <path>`). Each
non-empty, non-`#` line treats matching symbols as live roots:

```text
# Match by bare symbol name, qualified name, or relative_file:symbol_name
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

Proposed designs, not yet implemented:

- [ADR-0005: Blast radius before edits](docs/ADR-0005-blast-radius.md)
- [ADR-0006: Project-wide dead-code audits](docs/ADR-0006-dead.md)
- [ADR-0007: Reusable helpers and similarity](docs/ADR-0007-similar.md)
- [ADR-0008: Leftovers after a change](docs/ADR-0008-leftovers.md)
- [ADR-0009: Agent workflow and evidence](docs/ADR-0009-agent-workflow.md)

## License

Licensed under the [MIT License](../LICENSE).
