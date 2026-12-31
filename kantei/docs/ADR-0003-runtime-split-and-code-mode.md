# ADR-0003: Rust core and read-only Code Mode

> **Status:** Implemented. [ADR-0004](ADR-0004-read-only-review-cutover.md) supersedes project execution.

## Context

Kantei needs fast Git and source analysis together with provider SDKs
and existing authentication. A shell would let a reviewer run commands
in the target repository. Individual tool calls for every source lookup
would instead spend many turns gathering a single piece of evidence.

## Decision

### Rust core and Bun sidecar

Rust owns snapshots, metrics, embedded Kagami analysis, bounded reads,
stage scheduling, proof checks, the decision log and final verdict.
It embeds the [reviewer instructions](../prompts) and the generated inference
bundle at build time.

The [TypeScript runtime](../runtime) runs under Bun. It exchanges messages with
Rust over standard I/O, calls the selected provider and hosts QuickJS.
The OpenAI Agents SDK uses a configured client for API keys or Codex
OAuth. The Claude Agent SDK uses the Claude CLI with its built-in tools
disabled. Only the review tool is enabled.

Each request carries one trusted reviewer role and one native response
schema. For OpenAI, shared instructions, tool definitions and pinned
evidence stay fixed. Stage-specific evidence and a developer message
with the active role follow that prefix. Later tool turns append to
the same history. Claude receives the role in its system prompt.
Neither provider treats repository content as role instructions.

OpenAI uses strict Structured Outputs. Claude requests
schema output without counting submission as an evidence lookup.
Compatible endpoints must support the requested format. Rust checks
the whole final answer, including when an endpoint returns text.
It accepts a single surrounding JSON fence, not examples mixed with
prose or a truncated answer after a complete object. A change in
schema between roles can limit provider prefix reuse.

### Read-only Code Mode

Each [`exec` call](../prompts/exec.md) runs JavaScript in a fresh QuickJS context.
The model can combine independent lookups, filter their results and
emit up to 20 KiB. It has no shell, host filesystem or network access.
The provider client runs outside this context.

Rust serves the enabled helpers over the selected Git snapshots:

- `read_file` reads up to 300 lines at the base or head.
- `list_files` lists up to 500 paths.
- `rg` returns up to 100 matches, with at most 20 per file.
- `kagami_blast_radius` queries callers, callees and language bridges.
- `git_diff` pages through the diff at UTF-8 boundaries. It is not
  available to the [initial design challenger](SPEC-0002-approach-challenger.md).

All stages share up to four concurrent reads per review. Cancelling
a request or finishing a stage drops pending reads and stops their Git
processes. An in-progress Kagami query keeps its slot until completion,
but the runtime discards its reply.

## Alternatives

A pure Rust implementation would need to reproduce provider SDK
behavior. A pure TypeScript implementation would need a separate
integration with Kagami. The split keeps repository access and review
policy in Rust while letting the sidecar follow SDK changes.
