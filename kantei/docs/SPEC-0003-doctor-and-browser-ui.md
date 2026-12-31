# SPEC-0003: \`kantei doctor\` (Browser UI & Togi Runner Superseded)

> **Status:** Amended by [ADR-0004](ADR-0004-read-only-review-cutover.md) (browser UI checks and in-Kantei \`[togi]\` builds are superseded and scheduled for clean-break removal)

## 1. Motivation

Late host-environment failures (missing \`git\`, outdated Bun, or unconfigured inference credentials) should surface before any review starts, without requiring Docker, Playwright, Chromium, or UI build tools that read-only review does not use.

Rendered UI layout checks belong directly to \`togi\` (run by developers, agents, or CI on their own UI builds), and interactive browser checks belong to dedicated browser automation tools outside \`kantei\`.

## 2. \`kantei doctor\`

\`kantei doctor\` verifies read-only review prerequisites in a single pass:

\`\`\`bash
kantei doctor [--format <markdown|json>] [--repo <path>] [--backend <openai|claude>] [-p|--profile <name>] [--claude-bin <path>]
\`\`\`

Defaults: \`--format markdown\`, \`--repo .\`. When \`--backend\` is omitted, \`doctor\` inspects both \`openai\` and \`claude\` and passes backend readiness (\`auth\`) if at least one backend is ready.

### Checks Performed

| Check | Requirement | Failure Remediation |
| --- | --- | --- |
| \`git\` | \`git --version\` succeeds | Install \`git\` on \`PATH\` |
| \`bun\` | \`bun --version\` >= \`1.2.0\` | Install or upgrade Bun to >= \`1.2.0\` |
| \`auth_openai\` | \`~/.codex/auth.json\`, profile credentials, or \`OPENAI_API_KEY\` (never prints secrets) | Run \`codex login\` or export \`OPENAI_API_KEY\` |
| \`claude_bin\` | \`claude --version\` succeeds via \`--claude-bin\`, \`CLAUDE_CODE_EXECUTABLE\`, or \`PATH\` | Install Claude Code CLI or pass \`--claude-bin\` |
| \`auth_claude\` | \`ANTHROPIC_API_KEY\`, profile/cloud env, or \`claude auth status\` logged in | Run \`claude auth login\` or export \`ANTHROPIC_API_KEY\` |
| \`auth\` | Omitted \`--backend\` only: passes when \`openai\` is ready OR \`claude\` (\`claude_bin\` + \`auth_claude\`) is ready | Configure either OpenAI or Claude auth |

### Removed Checks (Clean Break per ADR-0004)
- \`docker\`
- \`playwright_core\`, \`chromium_binary\`, \`chromium_libs\`, \`chromium_launch\`
- \`togi\`

### Exit Codes
- \`0\`: all required checks passed.
- \`1\`: one or more required checks failed.

## 3. Superseded Sections

The former Stage-0 Playwright browser audit (\`[ui]\`, \`--browser\`, \`--skip-browser\`, \`runtime/ui_probe.ts\`) and in-Kantei \`[togi]\` runner are superseded by [ADR-0004](ADR-0004-read-only-review-cutover.md). Run \`togi check\` directly against built UI artifacts.
