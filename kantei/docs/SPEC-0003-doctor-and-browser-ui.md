# SPEC-0003: `kantei doctor`

> **Status:** Implemented. [ADR-0004](ADR-0004-read-only-review-cutover.md) removed browser and build checks.

## Host prerequisites

Use `kantei doctor` to check that the host can start a model review.
It does not test provider capacity or send a diff for inference.
Offline `plan` and `evidence` do not need Bun or credentials.

```sh
kantei doctor
kantei doctor --backend openai --format json
kantei doctor --backend claude --profile work --claude-bin /path/to/claude
```

The host needs `git --version` and `bun --version` to succeed, with
Bun 1.2.0 or later. The remaining checks depend on `--backend`:

- `openai`: `auth_openai` checks credential resolution. Configure a
  profile, run `codex login` or set `OPENAI_API_KEY`.
- `claude`: `claude_bin` checks the CLI with `--version`. Kantei looks at
  `--claude-bin`, `CLAUDE_CODE_EXECUTABLE` and `PATH` in that order.
  `auth_claude` checks for Claude credentials, including configured cloud
  providers, `ANTHROPIC_API_KEY` or a Claude Code login.
- Omitted: inspect both backends. The aggregate `auth` check passes if
  at least one is ready. An unavailable alternative does not fail it.

Use `-p` or `--profile` for a named profile. `--repo` identifies the
repository in the report (default `.`); it does not select the backend
from the project's `.kantei.toml`.

## Output

Markdown is the default. With `--format json`, the report contains `ok`,
`repo` and `checks`. Each check has a `name`, `passed` flag, `detail` and
optional `remediation`. Exit `0` means all required checks passed. Exit
`1` means one or more failed.

Run [Togi](../../togi/README.md) separately on a trusted UI build. Docker, browser binaries,
Playwright and Togi are not Kantei prerequisites.
