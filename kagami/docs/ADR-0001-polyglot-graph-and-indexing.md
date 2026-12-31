# ADR-0001: Polyglot Graph & Incremental Indexing

## Status
Accepted

## Context
Target repositories (such as `mekugi`) combine thousands of files across Rust, Go, TypeScript/JavaScript, Svelte, `justfile`, and Bash/POSIX shell scripts. Running full language servers (`rust-analyzer`, `gopls`, `tsserver`) on every invocation is slow, requires language-specific build environments, and still leaves `svelte`, `justfile`, and `sh` unindexed.

## Decision
1. **Standalone Rust CLI binary** using native `tree-sitter` grammars
   and `rayon` parallelism for source extraction.
2. **Svelte** is handled by splitting `<script>` / `<script module>` blocks (parsed with TypeScript/JavaScript grammars with exact line-offset remapping) and scanning template markup for component tags, event handlers, and Svelte 5 runes.
3. **Justfile** is parsed by a dedicated recipe/variable/alias frontend whose recipe bodies are delegated to `tree-sitter-bash`, giving full AST and IR coverage of shell commands inside recipes.
4. **File discovery** uses the `ignore` crate to honor `.gitignore`, `.ignore`, and skip VCS/meta directories (`.git`, `.svn`, `.hg`, `node_modules`, `target`, `vendor`, `.kagami`) by default, while supporting `--path <glob>` filtering.
5. **Content-addressed cache** shared across Git worktrees. The CLI
   keeps per-file extracts and snapshots [outside the checkout](CONTRACT-cli.md).
   Embedded consumers can build graphs in memory without this cache.
6. **Source and bridge precision** (amended by [Kantei ADR-0004](../../kantei/docs/ADR-0004-read-only-review-cutover.md)).
   Graph edges carry a confidence of `exact`, `resolved` or `heuristic`
   from syntax, scope resolution, Markdown references, literal includes
   and language bridges (`WireContract`, `ExecTarget`, `EnvKey`).
   An external SCIP index cannot represent arbitrary snapshots and is
   no longer supported.

## Consequences
- Cold index of ~8,000 files finishes in a few seconds; warm incremental queries finish in milliseconds.
- Tree-sitter scope resolution cannot prove all dynamic-dispatch edges (Go interfaces, Rust `dyn Trait`, proc-macros); those are explicitly marked with lower confidence rather than silently dropped or over-claimed.
