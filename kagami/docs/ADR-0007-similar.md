# ADR-0007: Find reusable helpers with `similar`

## Status

Proposed. The [CLI contract](CONTRACT-cli.md) describes shipped behavior.

## Context

A search for pairs of existing functions cannot compare a helper that
has not been written. After the edit, the helper may still be too small
to pass the structural size filter.

In one Go codebase, four helpers in the same package took a string,
sanitized it, split it into fields and joined them with a single space.
Each had seven canonical IR nodes. The default minimum of twelve missed
all four. On the same non-test Go sources with no output cap, lowering
the minimum to seven increased the report from 4 pairs to 27; lowering
it to one produced 291. The four helpers alone produced six pairs, but
only one reuse decision.

Conversely, two unrelated enum-to-string mappings can score 1.0 under
[canonical normalization](ADR-0003-canonical-ir-and-similarity.md).
Structural similarity is evidence of shape, not shared responsibility.

## Decision

Keep `kagami similar` as the exploratory structural search, including
its raw scores, pair filters, Markdown and fenced code support. Add a
**reuse view** for the [agent workflow](ADR-0009-agent-workflow.md) and
manual use. Proposed examples:

```text
kagami similar --reuse --path src/cards --uses strings.Fields
kagami similar --reuse --path src/cards
```

**Before implementation**, use the destination and available evidence
about the task: named operations, types, identifiers and nearby callers.
A host can supply these directly. For a manual lookup, repeat `--uses`
to name operations. In the first example, look for helpers that use
`strings.Fields` and are accessible from `src/cards`. In the second,
compare existing helpers in `src/cards` with the rest of the checkout.
Neither search confines candidates to that directory.

Return a candidate's signature, definition, relevant use and access
constraints. Do not guess intent from a directory alone. A result of
"no existing pairs" is not evidence that there is no reusable helper.

**With a draft or completed edit**, compare changed helpers and local
closures against existing implementations and each other. Retain the
normal IR search for larger bodies. Give small helpers a separate
comparison that preserves resolved dependencies, operation order,
inputs, outputs, meaningful literals, error handling and side effects.
Consider moves that make previously separate helpers share one owner.

Group matches by a common implementation, not every pair or a chain
of weak similarities. Prefer an accessible, tested definition. Show why
it fits, what differs and when reuse would cross a package boundary.
An illustrative result:

```text
Reuse candidate · displayText(string) string · view/text.go:18
Same sanitizer, whitespace splitting and separator
Also implemented by cardText, chartText and statusText in package view
```

## Consequences and checks

Do not lower the global size threshold or equate a score with a
recommendation to extract. Leave business responsibility and whether
a shared abstraction simplifies the callers to the developer or Kantei.

Replay the lookup before the second helper exists. After all four exist,
expect one group. Test a changed separator, a different sanitizer,
an inaccessible private helper, unrelated enum mappings and a generic
getter as near misses. A missing type or an incomplete search must not
increase a candidate's rank.
