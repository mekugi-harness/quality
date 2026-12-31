Run raw JavaScript (not JSON, a quoted string or Markdown fences) in a
fresh QuickJS async sandbox. Use only the enabled `tools.*` functions.
There is no Node, filesystem, network, import, subprocess or `console`
access. Unawaited promises are discarded.

Locate symbols before reading bodies and read only needed line ranges.
Batch independent reads with `await Promise.all(...)` or
`await Promise.allSettled(...)`. Filter and slice in JavaScript before
calling `text(value)` to stay within 20 KiB of output per turn. Strings
are emitted directly; other values are JSON-encoded.

Start an investigation with a short `// Check: <question>` comment.
This preserves the open question alongside your lookup across a context
reset. Update it as you narrow the investigation.
