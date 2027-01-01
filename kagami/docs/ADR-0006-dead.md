# ADR-0006: Keep `dead` a whole-project cleanup audit

## Status

Implemented. See the [CLI contract](CONTRACT-cli.md) for options and limits.

## Context

A cleanup can start with a clean working tree and years of unused code.
A report limited to new findings would be empty. Conversely, a public
helper with only test callers may still serve downstream packages.
Counting references alone also misses a disconnected cycle in which
each function calls another.

## Decision

Answer **what is unreachable in this snapshot?** No Git history, agent
session or prior scan is required. Keep [change attribution](ADR-0008-leftovers.md)
out of this command. A project audit includes old and new findings.

Preserve these distinct queries:

```sh
kagami dead
kagami dead --kinds all --limit 0
kagami dead --scope all --kinds all --limit 0
kagami dead --explain kagami/src/ir/similar.rs find_similar
```

The default audits production code. The second also includes document
findings and removes the Markdown row cap. The third **adds tests as
live roots**, so it may report fewer unreachable production symbols.
Scope changes reachability; limits and report path filters do not.

Follow paths from known entry points, registrations, generated roots
and explicit allowlists. Respect conditional dispatch and build context.
Keep [documentation reachability](ADR-0004-markdown-support.md) separate:
a stale example cannot keep production code alive.

Group findings by what the evidence establishes:

- No observed incoming references, or an unreachable group whose members
  reference each other. Show the group once with its members and edges.
- Reachable only from tests. Show a test path and any public exposure.
- Orphaned files, documents, broken links, anchors and stale references.
  Check file-level imports, embeds and registration before calling a
  file orphaned.
- Possibly unreachable branches inside live functions. Cite the condition
  and the local evidence, such as a preceding guard that already returns
  for that case. Do not infer branch reachability from caller counts.

Keep potential external entry points, framework discovery, dynamic
dispatch and analysis gaps visible as qualifications. Propagate
uncertainty to dependent helpers. Do not drop uncertain candidates from
a comprehensive audit or present them as proven unreachable.

## Consequences and checks

`--explain` must account for a live, unreachable or excluded target.
For example, [find_similar](../src/ir/similar.rs) is a public API with
[a test caller](../tests/integration.rs). The example above reports no
production caller. Adding `--scope all` shows the path from a test.
Show both facts rather than turning the first into permission to delete.

Only claim proven unreachability inside a stated closed boundary with
complete relevant analysis and no unresolved route into the group.
Even then, report evidence for review, not an automatic deletion.

Verify an isolated cycle, a live recursive pair, a test-only export,
a dynamically registered callback, an allowlisted root and a skipped
source file. An unchanged orphan belongs here even when the corresponding
`leftovers` report is empty.
