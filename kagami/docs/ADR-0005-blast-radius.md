# ADR-0005: Show consumers and siblings before edits with `blast-radius`

## Status

Proposed. The [CLI contract](CONTRACT-cli.md) describes shipped behavior.

## Context

A developer about to remove a registration needs to know who installs
it and which adjacent registrations must survive. A list of everything
within three hops obscures both answers. Asking for likely caller paths
up front also assumes the developer already knows the dependencies.

There are two distinct sources of error. In this workspace, asking for
`new` in [cache.rs](../src/cache.rs) can select one of two constructors.
Even with a unique target, [a direct call](../src/config.rs) and
[a callback passed to a mapper](../../kantei/src/kagami.rs) can both
appear as calls to `parse_allowlist`.

## Decision

Make the first Markdown view answer **what would this edit affect?**
Use the same exact target lookup as [dead explanations](ADR-0006-dead.md).
Resolve qualified names, owners, imports, receiver types and signatures
where supported. Return candidates with locations for ambiguous names.
A substring match is a suggestion, never the selected definition.

Index the effective checkout once. A file, symbol or Markdown heading
focuses the question, not the index. Support multiple file/symbol targets
in one query. Keep each target's result or diagnostic, even when several
share a consumer. Do not mix checkouts. Proposed batch form:

```text
kagami blast-radius --target src/plugin.rs install \
  --target src/plugin.rs install_plugins
```

- Lead with direct production consumers at the **use site**, not the
  span of the containing function. Group repeated sites without losing
  their locations. Separate tests, documentation and generated bindings.
- Distinguish calls, callbacks, other references, implementations,
  registrations and cross-language contracts. Show uncertain dispatch
  separately. For indirect impact, give a path through the direct
  consumer. A verified first hop does not verify the rest of the path.
- Show **siblings** with the reason they belong together: variants of
  one enum, implementations of one interface, handlers in one registry,
  or paired encoders and decoders for one wire type. A peer is not a
  caller. Shared spelling, file proximity or a link to the whole file
  is insufficient. Preserve [file anchor semantics](ADR-0004-markdown-support.md).

Illustrative first view for `kagami blast-radius src/plugin.rs install`:

```text
install · src/plugin.rs:60
Call      src/server.rs:74      start_server
Tests     src/cloud_tests.rs:603, tests/plugins.rs:45
Sibling   install_plugins       registered by start_server
```

Keep direction, depth and full traversal available. Summarize elided
groups with counts and the exact expansion command. A proposed
`--focus` filters displayed paths without excluding consumers from
discovery. Count consumers outside that focus. Preserve the published
index restriction of explicit `--path` calls, label their scope and
never use that restriction implicitly in the agent workflow.

## Consequences and checks

The [host](ADR-0009-agent-workflow.md) can ask about a proposed deletion
without predicting which files to inspect. Keeping individual sites costs
more than storing a single edge per caller, but the compact view need not
print every path.

Replay a registration with two test callers and a production caller in
another package. The default query must find all three. A restricted
query that sees only the tests must say so. Include two constructors
named `new`, a shadowed callback, a same-named unrelated registration
and an unresolved receiver as controls.
