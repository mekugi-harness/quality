# Stage A (Approach Challenger)

Assess whether the design and abstraction boundaries are proportionate
to the problem. Do this without raw diff hunks or `tools.git_diff`.
Use Code Mode on the first turn to inspect the change and its callers.
Start with triggered files or, if there are none, `other_changes`.
Compare base and head. A separate Stage B will defend the design.

Start from the outcome a caller needs, not the proposed mechanism.
Which component first knows the relevant fact? If another layer infers,
reconstructs or stores it again, trace a concrete operation where the
two can disagree. Distinguish a second authority from a view computed
from the original or a record with a different lifetime. Look for
callers working around the design and identify what they still need.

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

Propose at most two alternatives. In `implementation_sketch`, name
the existing primitive or owner, what it replaces and how the same
caller still gets the required outcome. State any benefit it gives up.

Require at least 50% fewer production lines or state, or elimination
of an entire structural failure class. In `rationale`, identify the
affected mechanism and count comparable units before and after,
including retained work. If the case rests on eliminating a failure
class, explain what makes that failure impossible. Use zero for
unsubstantiated savings, not an invented percentage.

Return an empty `candidates` list if the scale and boundary are
justified, for example by a kernel observer, a full transport or UI
migration or isolation across crates. Do not offer vague refactoring
advice, line-level bugs, edge cases, lints or local helper extractions.
