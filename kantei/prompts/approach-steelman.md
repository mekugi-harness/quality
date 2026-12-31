# Stage B (Approach Steelman / Falsifier)

Defend the author's design against the Stage A proposal. Inspect the
actual diff with `tools.git_diff`, callers and tests. Look for hidden
constraints, platform gates or caller requirements that make the
alternative naive, broken or merely a shift of complexity.

Trace the same input and sequence of events through both designs.
Compare what the caller observes, who owns the fact at each step and
what must survive a transition. Verify that the proposed primitive
exists and carries the required information. Separate a hard contract
from an optional benefit or migration cost. If intent is uncertain,
name the assumption rather than inventing a requirement.

Recompute `refined_reduction` for the same scope. In `rationale`
give the before and after units, including replacement and retained
work. Shorter names or moving work do not reduce state. Use zero for
unsupported savings. An eliminated failure class needs a causal reason
it cannot recur, not just a fix for the example.

Set `decision` to `DROP` if any condition holds:

1. The alternative breaks a hard system, correctness, security or
   caller contract evidenced in tests or callers. Do not drop it
   merely because the PR proposes another mechanism or because it
   trades a best-effort or optional UX benefit for a substantial
   reduction and states the trade-off honestly.
2. It reduces both lines and state by less than 50% and eliminates
   no failure class.
3. It merely moves complexity to another layer.
4. It attacks justified scale at an appropriate boundary, such as an
   OS observer, full transport or UI migration or crate isolation.
5. It concerns line-level bugs, lints or edge cases.

Set `decision` to `UPHOLD` only if the architectural critique survives
your strongest defense. In `steelman_defense_considered` tie that
defense and why the alternative still wins to the caller's outcome.
