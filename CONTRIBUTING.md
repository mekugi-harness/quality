# Contributing to Quality

Run commands from the workspace root. Use stable Rust (edition 2024),
Git, [just](https://github.com/casey/just), [cargo-nextest](https://nexte.st/), Python 3.11+ and the
[Bun version pinned here](.bun-version). CI compares generated bundles byte for byte.

```sh
just check              # all runtime, formatting, lint, test and CI checks
just check kantei       # or one package
just build togi         # optimized binary with the committed worker
just install kagami     # install one command with Cargo
just plan origin/main   # checks and rebuilds for the tracked diff
```

See [the recipes](justfile) for individual checks. Keep pull requests focused,
add tests for behavior changes and update the relevant CLI or library
contract. Contributions are licensed under the [MIT license](LICENSE).

## Where changes belong

- [Kagami](kagami/README.md) owns offline analysis, including test classification.
  Keep the library usable in memory without the default CLI feature.
  Bump `PARSER_VERSION` when changing extraction or AST recovery.
  See the [architecture](kagami/docs/SPEC-0001-architecture.md), [CLI](kagami/docs/CONTRACT-cli.md) and [IR](kagami/docs/CONTRACT-ir.md) contracts.
  Run `just self-check` for a smoke test. To profile analysis of a trusted
  checkout, run `just profile-sources ../checkout`. Compare output counts
  and repeat with a fixed `RAYON_NUM_THREADS` on the same revision.
- [Kantei](kantei/README.md) owns the Git snapshots, review orchestration and
  [evidence rules](kantei/docs/CONTRACT-cli-and-output.md). Edit reviewer instructions in
  [kantei/prompts](kantei/prompts). Start with [shared rules](kantei/prompts/shared.md), then the file for
  the role. Rust embeds these files at compile time. JSON schemas
  stay in [prompts.rs](kantei/src/prompts.rs) and [approach.rs](kantei/src/approach.rs).
  After runtime or Bun changes, run
  `(cd kantei && bun install --frozen-lockfile && bun run build)`.
  Commit updates to the `kantei/src/dist/` bundle separately.
- [Togi](togi/README.md) owns rendering and layout checks. Pair each defect
  fixture in `togi/src/fixtures.rs` with a near miss. For a false positive,
  add the failing near miss first. Judge new findings on a real build
  with `just shots` and update measured accuracy when it changes.
  After editing the worker, its dependencies or Bun, run `just bundle`
  and commit `togi/runtime/dist/snapshot.js` separately. Bun applies the
  happy-dom patch on install. When upgrading, retest the patch with the
  snapshot tests, not just a replay of previously captured HTML.
- [togi-report](togi-report/src/lib.rs) defines the JSON that `togi check --format json` writes.
  Keep the rendering engine out of this library.

## CI selection

[The planner](ci/plan.py) compares a main push with its previous tip, or a pull
request's merge result with its base. It follows resolved dependencies
in `Cargo.lock`. For example:

| Change | Packages checked | Commands rebuilt on release |
| --- | --- | --- |
| `kagami/src/main.rs` | Kagami | Kagami |
| Kagami library | Kagami, Kantei | Kagami, Kantei |
| Togi worker | Togi | Togi |
| `togi-report` schema | togi-report, Togi | Togi |
| Kagami integration test | Kagami | None |
| Documentation or version only | None | None |

CI always runs planner and archive tests. The first push and a manual
CI run check everything. A shared build setting can also select the
whole workspace. Keep each package in a directory matching its name,
with command entry points in `src/main.rs`.

## One release

1. Run `just bump X.Y.Z` once. Commit the root `Cargo.toml` and
   `Cargo.lock` together. Do not bump individual tools.
2. Push the commit to `main` and verify CI. Sign a matching tag on that
   commit with `git tag -s vX.Y.Z -m "Quality vX.Y.Z"`, then push it
   with `git push origin vX.Y.Z`.
3. [Release](.github/workflows/release.yml) compares the tag with the previous published release,
   not the last push. Each Linux runner builds the affected commands
   and copies unchanged ones from the previous archive after checking
   its SHA-256. A missing or damaged download stops publication.
4. Both runners execute every command with `--version`. Check the
   [published archives](https://github.com/mekugi-harness/quality/releases), matching checksums and `VERSIONS.txt`.
   A reused binary keeps its original build version.
