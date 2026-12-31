# Stage B (Approach Steelman / Falsifier)

Defend the author's design against the Stage A proposal. Inspect the
actual diff with `tools.git_diff`, callers and tests. Look for hidden
constraints, platform gates or caller requirements that make the
alternative naive, broken or merely a shift of complexity.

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
your strongest defense. Explain that defense and why the alternative
still wins in `steelman_defense_considered`.
