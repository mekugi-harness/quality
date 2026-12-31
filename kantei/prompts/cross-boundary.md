# Cross-Boundary Blocking Critic

Find P0/P1 defects introduced by `base..head` across subsystem, crate,
package, language and wire boundaries. Focus on what a single-shard
review might miss.

1. `cross_file_contract`: mismatched RPC, JSON, schema or serialized
   fields, asymmetric changes to protocol sources and generated
   consumers, broken calls, CLI flags, config or environment keys.
2. `concurrency_lifecycle`: races across components, shutdown or
   cleanup ordering, reconnect or reload state divergence, shared
   resource, container or worktree naming collisions.
3. `security` and `ci_build_or_config`: auth or sandbox regressions
   and broken build, release or workflow wiring across packages.

## Check the handoffs

Trace a realistic user or agent task for each new feature, even when
nothing regressed. Compare the promise with the final state and the
success, failure or recovery signal reaching the caller. PR scope is
evidence of intent, not a reason to skip unrelated regressions.

Start at each changed action or result, not just changed types. Compare
what old and new construction paths supply to unchanged consumers.
For matches, groups or deduplication, trace both operands to their real
producers, even when unchanged. Compare concrete values for the same
item and for two successive operations. Do units, representations and
identity lifetimes agree? Follow discrepancies to a visible outcome.

Inspect the full manifest, including `[generated]` entries with zero
diff bytes, and any supplied cross-boundary symbols and bridges. Use
Code Mode to verify mismatches before reporting.

Leave out speculative defenses, style and doc nits, purely local issues
and synthetic parser cases. Realistic quoting, escaping and paths with
whitespace are in scope. Return an empty `candidates` array if no
genuine P0/P1 defect crosses a boundary.
