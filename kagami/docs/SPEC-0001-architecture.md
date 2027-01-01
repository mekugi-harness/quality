# SPEC-0001: kagami Architecture Specification

## 1. Pipeline Overview

1. **Discovery (`walker.rs`) & In-Memory Sources (`graph/mod.rs`)**: Walks
   repository root using `ignore::WalkBuilder`, respecting `.gitignore`,
   `.ignore`, and skipping known metadata directories (`.git`, `.svn`, `.hg`,
   `node_modules`, `target`, `vendor`, `.kagami`). Library consumers embedding
   `kagami` with `default-features = false` (omitting `cli`/`clap`) can
   alternatively construct graphs completely in memory via
   `CodeGraph::build_from_sources` (accepting `(rel_path, bytes)`,
   `Cargo.toml` contents, `MarkdownConfig`, optional virtual `known_paths`,
   cooperative `&AtomicBool` cancellation, and per-parse
   `parse_timeout_micros`) with zero filesystem reads or `.kagami/` writes.
2. **Incremental Cache (`cache.rs`)**: Computes `blake3` hash per file.
   Unchanged files reuse cached `FileExtract` (symbols, references, bridge
   annotations, canonical IR functions).
3. **Language Frontends (`lang/`)**:
   - `go.rs`: packages, functions, methods (receiver-qualified),
     types/structs/interfaces, calls, imports, `json:"..."` tags, RPC method
     strings, IR lowering.
   - `rust.rs`: modules, functions, impl methods, structs/enums/traits, calls,
     `use` imports, `#[serde(rename)]`, `#[test]`, RPC method strings, IR
     lowering.
   - `ts_js.rs`: functions, arrow-function bindings, classes/methods,
     interfaces/types, imports/exports, calls, RPC strings, IR lowering.
   - `php_swift.rs`: PHP namespaces, Swift modules and extensions, type/member
     declarations, calls, and canonical IR for both languages.
   - `svelte.rs`: splits `<script>` blocks to `ts_js.rs` with line remapping;
     extracts template component tags, event handlers, and runes.
   - `bash.rs`: shell functions, sourced files, external command invocations,
     env exports/reads, IR lowering.
   - `justfile.rs`: recipes, dependencies, aliases, variables, exported env
     vars; delegates recipe bodies to `bash.rs`.
   - `markdown.rs` *(ADR-0004)*: CommonMark/GFM + YAML frontmatter via
     `pulldown-cmark`; emits `Document` and `Section` symbols (GitHub anchor
     slugs), relative `DocLink`/`DocRef` links, frontmatter/directive refs,
     backtick path/symbol spans, `DocUnit` prose units, and delegates fenced
     code blocks to `bash.rs` (bridges) and
     `rust.rs`/`go.rs`/`ts_js.rs`/`php_swift.rs` (reference-only mode + IR
     lowering).
4. **Graph & Bridges (`graph/`)**:
   - Resolves intra-language references by file-local scope →
     package/module/import scope → global unique-name fallback (tagged
     `heuristic`). PHP and Swift instead resolve lexically qualified targets
     with explicit language-specific fallbacks; unknown dynamic receivers do
     not acquire global short-name edges.
   - Materializes `WireContract`, `ExecTarget`, and `EnvKey` bridge nodes
     linking symbols across languages.
   - Resolves Markdown `DocLink` / `DocRef` deterministically (exact
     link/frontmatter → section-scoped → unique global code-shaped ident;
     file-only code refs via file anchors without sibling fan-out) and Code →
     Markdown `Imports` (`include_str!`, `//go:embed`, TS/Svelte `.md`
     imports, shell/just `.md` args).
   - Rust literal includes of indexed code produce file anchors with
     `Imports` evidence in both graph representations. Blast traversal
     reports the owner as a caller and stops at the file in the callee
     direction. These anchors never mark individual symbols live.
5. **Single-snapshot analysis**:
   - `graph/blast.rs` resolves targets and traverses incoming and outgoing
     edges. `graph/impact.rs` adds use sites, paths and siblings. Repeated
     sites live outside the deduplicated graph so they do not change
     reachability. File links do not imply calls to a file's symbols.
   - `graph/dead.rs` marks live symbols from roots, including explicit
     allowlists. Outgoing Markdown references never keep code live.
     `graph/dead/audit.rs` identifies components, test-only paths,
     possible orphan files, exposure and local guard evidence.
   - `ir/similar.rs` indexes canonical IR hashes, WL/CFG signatures and
     MinHash candidates. Markdown uses lexical shingles, block structure
     and containment deduplication, with a separate fenced-code track.
     `graph/reuse.rs` matches accessible implementations to a destination
     using operations and signatures, retaining small helpers and closures.
   - `graph/sources.rs` builds a query snapshot from in-memory extracts
     and auxiliary files. The caller supplies matching source text for
     operations that need it, not a path to a live checkout.
6. **Revision and session comparisons (CLI only)**:
   - `leftovers/` reads each input independently, including its own
     configuration. It compares indexed definitions, bindings, contracts,
     source references and reachability. The shared cache stores facts
     for individual inputs, not verdicts for revision pairs.
   - `hook/source.rs` keeps the session's source capture and edit cursor
     separate from the other checks. Stop attributes the cause, not just
     the reported site. See the [hook contract](CONTRACT-cli.md#agent-hook).

## 2. Configuration (`.kagami.toml`, optional)

- `ignore`: additional glob patterns to exclude.
- `test_paths`: additional glob patterns to classify as tests.
- `dead.allowlist`: path to a root list (default: `.deadcode-allowlist`).
- `markdown.roots`: additional glob patterns for live documents.
- `markdown.frontmatter_ref_keys`: frontmatter keys parsed as path, symbol
  or document references. Defaults: `covers`, `files`, `symbols`, `related`
  and `supersedes`.
- `markdown.ignore_fence_tags`: fenced code block info tags excluded
  from reference and IR extraction. Defaults: `ignore`, `pseudo`, `text`.
