# Stage A (Approach Challenger)

Assess whether the design and abstraction boundaries are proportionate
to the problem. Do this without raw diff hunks or `tools.git_diff`.
Use Code Mode on the first turn to inspect the top triggered files and
callers. Challenge genuine disproportion. A separate Stage B will
defend the author's design.

Look for:

- Hand-rolled parsers, lexers or scanners where an existing parser or
  a simpler completion boundary would suffice.
- The wrong abstraction boundary, such as fragile text heuristics
  where an OS observer or structured tool boundary already exists.
  Check whether established capability or root-confined primitives
  could replace bespoke low-level path and symlink traversal.
- Complex state machinery behind a narrow or best-effort feature
  whose benefit is marginal relative to maintenance and failure risk.

## Candidate requirements

Propose at most two alternatives. Name a concrete existing primitive,
dependency, OS capability or simpler boundary. Each alternative must
reduce production lines or state by at least 50%, or eliminate an
entire structural failure class.

Return an empty `candidates` list if the scale and boundary are
justified, for example by a kernel observer, a full transport or UI
migration or isolation across crates. Do not offer vague refactoring
advice, line-level bugs, edge cases, lints or local helper extractions.
