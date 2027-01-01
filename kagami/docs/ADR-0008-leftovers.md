# ADR-0008: Detect incomplete changes with `leftovers`

## Status

Implemented in the CLI and at Stop. See the [CLI contract](CONTRACT-cli.md) for
coverage and the distinction between verified and advisory findings.

## Context

Removing a function can leave its caller in an untouched file. Removing
a caller can instead strand a helper in another package. A current
[dead-code audit](ADR-0006-dead.md) cannot explain both cases: the
deleted function no longer exists to be marked dead, and the stranded
helper is indistinguishable from old debt without the previous graph.

## Decision

Answer **what did this change leave behind?** Compare two source
snapshots without modifying either:

```text
kagami leftovers
kagami leftovers --base main
kagami leftovers --base HEAD~1 --head HEAD
```

The first compares `HEAD` with the current working tree, including staged
and unstaged results and eligible untracked sources. The second replaces
`HEAD` with the named base. The third compares the two named revisions
directly, independent of local edits. Resolve refs once. Do not silently
substitute a merge base, empty tree or unrelated checkout. A missing
baseline makes the comparison unavailable.

The CLI selects the inputs. The [agent hook](ADR-0009-agent-workflow.md)
uses its own attributed baseline instead. In either case, analyze each
snapshot independently. Restrict the **causes** with `--path`, never
the locations where consequences can be found.

1. Identify added, removed or changed definitions, registrations, keys,
   roots and references. Match moves and renames using qualified identity
   and source evidence, not line numbers or matching short names alone.
2. Follow former callers, dependencies and contracts in both directions.
   Check their current status, including unchanged files, tests and
   documents. Include newly introduced unreachable definitions.
3. For **every removed symbol**, look for its old name and known aliases
   in surviving string literals. A rename that retires the old name
   triggers the same check. No reference edge or explicit registration
   is required. Check whole identifiers inside longer messages as well
   as exact string values.
4. Group results by cause. Show the old relationship or name, what
   changed, the surviving site and any unresolved alternative. Exclude
   pre-existing problems without a new consequence.

Look for dangling consumers, newly unreachable helpers or cycles,
obsolete branches, unowned registrations or configuration, stale tests
and fixtures, and instructions that still advertise a removed feature.
A surviving reference to a removed target is distinct from a missing
import caused by a skipped file. Changes to parser coverage, ignore rules
or build selection alone are not proof of removal.

## Example: a symbol disappears but its name survives in strings

The only edit removes an export from a module that still exists:

```diff
--- a/src/commands.ts
+++ b/src/commands.ts
@@ -12 +11,0 @@
-export function exportCsv() { return renderReport("csv"); }
```

Two files are unchanged. The menu imports the module as `commands`.
The tip contains only prose; no code edge points back to the function.

```text
src/menu.ts:8   commands["exportCsv"]()
src/tips.ts:4   const tip = "Try exportCsv to save this view."
```

Even `kagami leftovers --path src/commands.ts` should report both:

```text
Removed exportCsv · src/commands.ts:12 (base)
2 leftover string references
  Verified  src/menu.ts:8  commands["exportCsv"]() · missing export
  Inferred  src/tips.ts:4  "Try exportCsv to save this view."
```

The menu lookup resolved to that export before the edit and no
replacement exists now. The tip needs review: the literal survives, but
its intended meaning is not proven. Removing the menu lookup must still
leave the tip as a finding. Do not match `exportCsvPreview` by substring
or report a lookup on an unrelated module that still exports `exportCsv`.

## Example: untouched tests

Suppose a change deletes the `Hosted` variant and its production handler.
A library-only build passes, but eight test constructions survive in
five untouched files. An illustrative Markdown summary:

```text
Removed Server::Hosted · src/server.rs:53 (base)
8 surviving constructions in 5 test files
  tests/support.rs:81 · tests/cache.rs:321 · 3 more files
```

Show how to expand the remaining sites. If the last live caller of a
helper disappeared, show that edge instead. If a guide still recommends
a removed command, cite the passage and distinguish explicit references
from prose that needs review.

## Consequences and checks

A comparison costs more than scanning changed files. Reuse source
extracts and check the affected relationships against both full graphs.
Return partial evidence rather than a clean result if either side lacks
relevant coverage.

Replay both directions of removal. A valid re-export, an intentional
compatibility reader, a negative assertion, a historical changelog
and an already unreachable helper must not become new defects. If a
move or a branch's purpose is ambiguous, report the uncertainty rather
than recommending deletion.
