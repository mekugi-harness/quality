# ADR-0009: Deliver source evidence at the point of change

## Status

Partially implemented. All four analyses are available independently.
The existing [agent hook](CONTRACT-cli.md#agent-hook) checks attributable
leftovers at Stop alongside dead code and structural pairs. Automatic
inspection, pre-write feedback and reuse searches are deferred. The
workflow below describes the intended delivery points, not additional
hooks to register.

## Context

An instruction to check every edit adds cost even when there is no
relevant dependency. A check at Stop alone arrives too late to guide
the design. A helper search also needs to happen before there are two
implementations to compare.

In a sample of 1,002 direct invocations across 248 agent sessions,
995 used default Markdown. All 584 blast-radius requests did so; 100
piped the result through `head` or `rg`. Of 412 successful standalone
blast reports, 197 hit a display limit, 140 of them explicitly set.
This is evidence about usage across versions, not analysis accuracy.

## Decision

Give agents short Markdown at existing decision points. Keep all four
commands independently useful without an agent. Do not require JSON
filtering, an extra planning turn or a checklist of shell commands.

### When to surface a result

1. **Session start or checkout change.** Capture a baseline for that
   checkout and warm reusable indexes asynchronously. Ordinary work
   can proceed. If edits start before capture, do not pretend the
   resulting baseline predates them.
2. **Focused inspection.** On a definition or a relevant source range,
   attach [blast-radius](ADR-0005-blast-radius.md) evidence for the
   selected symbols. Include direct consumers, relevant siblings and
   material gaps. Do not flood every file read with a traversal.
3. **Before a write.** If the host can see the proposed edit, identify
   affected definitions against the old source. Surface unseen consumers
   before removing an export, changing a shared signature or dropping
   a registration. Use [similar](ADR-0007-similar.md) when operations
   or a draft reveal a reusable helper. A routine local edit with no
   relevant evidence needs no message.
4. **After a coherent batch and at Stop.** Run
   [leftovers](ADR-0008-leftovers.md) for attributable changes and
   `similar` for new or changed implementations. Recheck the final
   state, not a transient half-renamed batch. Include consequences in
   untouched files, even [a surviving string literal](ADR-0008-leftovers.md#example-a-symbol-disappears-but-its-name-survives-in-strings)
   with no call edge. Do not ask the agent to clear unrelated old debt.
5. **Explicit project cleanup.** Use [dead](ADR-0006-dead.md) to see
   accumulated findings even with a clean checkout. Use `leftovers`
   to verify the cleanup itself.

A host that can safely defer a high-impact write may return unseen,
verified consumer sites once, before applying it. A repeated proposal
against unchanged evidence does not require another check-in. Never
replay a script to accomplish this. A script can compute its writes
dynamically; use the resolved operation, not script text. A host with
only completed-edit events can check the result but cannot prevent the
edit. Keep feedback separate from file contents and command stdout.

### What an agent can trust

Use one evidence model across terminal output, hooks and integrations.
For each claim give a location and a reason, grouped when shared:

- **Verified:** the source establishes this relationship under the
  stated conditions. Use it directly to locate the affected site.
- **Inferred:** show the assumption and the evidence to inspect.
- **Unresolved:** name the missing information or competing targets.

Report scope and coverage separately. **Complete** means the requested
analysis finished within the stated inputs and supported constructs.
**Partial** identifies relevant skips, unsupported resolution, timeouts
or stale inputs. **Unavailable** means no valid answer for that part.
A verified caller can coexist with a partial caller list. Never turn a
missing edge into proof of absence. Do not relabel legacy confidence
values as verified without examining the resolution rule.

Lead with the change and the sites to inspect. Show counts and an
expansion command for omitted rows. Display limits are not analysis
failures. Keep limitations visible even when there are zero findings.
Retain stable JSON for automation; version incompatible changes rather
than changing published shapes in place.

### Ownership and intervention

- The Kagami library analyzes **one snapshot** deterministically and
  offline. Reuse its graph for multiple questions. Keep Git, agent
  state, model calls and disk writes out of embedded analysis.
- The CLI selects revisions for `leftovers`. The hook owns per-session,
  per-checkout baselines and edit attribution. Compare facts outside
  the single-snapshot library. Match causes to completed edits, not
  just findings to edited lines. Distinguish pre-existing dirty files,
  concurrent changes and cancelled attempts from this agent's work.
- [Kantei](../../kantei/docs/ADR-0004-read-only-review-cutover.md)
  owns pinned review inputs, comparison and semantic judgment. It
  consumes the same source facts in memory. Kagami does not decide
  whether two features should share a business rule.

Keep reuse and inferred findings advisory. Only a verified new defect
with sufficient coverage and clear attribution may interrupt completion.
Use the host's existing feedback protocol. Report incomplete checks
without blocking on speculation or replacing a good baseline. Retry the
uncovered work when coverage returns. Suppress repeated feedback for
the same cause and evidence; a correction followed by a regression is
a new event.

For example, suppose an agent proposes deleting `exportCsv`:

1. Before the write, `blast-radius` shows the menu lookup at
   `src/menu.ts:8`. The agent can update both files together.
2. If the lookup survives the batch, `leftovers` can now establish a
   **new defect**, not just a dependency. With a complete comparison
   and a clear owner, the host can ask the agent to fix it at Stop.
3. Once the lookup is gone, the tip at `src/tips.ts:4` still mentions
   `exportCsv`. Report it for review even if the agent fixed the menu
   in the first batch. The name alone cannot block completion.

## Consequences and rollout

This trades some indexing and host integration work for fewer explicit
queries and fewer follow-up repairs. First replay known misses and
accepted fixes, with paired negative controls from each command ADR.
Keep session contents private; publish reduced source fixtures. Compare
cold, warm and embedded results. Measure the proposed policy silently
before enabling interruptions or retiring procedural guidance.

Proposed acceptance targets on held-out cases, not measured results:

- At least 99% precision for verified direct callers and 98% recall of
  known direct callers. Separately, surface at least 98% of known
  affected consumers before the edit on capable hosts.
- Catch at least 95% of historical incomplete removals, including
  string-only references. Find every labeled identical small-helper
  group and achieve at least 95% precision on reuse suggestions.
- Zero silent incomplete checks, repeated unchanged warnings or
  mandatory extra commands for routine edits.

Report sample sizes, misses, abstentions and false interruptions by
language and host. Measure added latency, memory and Markdown tokens
alongside accuracy. A missing host capability or empty sample is not a
passing result.
