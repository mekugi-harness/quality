# Quality

Three command-line tools for checking plans, source code, Git diffs and
built web apps. Use them independently or as separate steps in CI.

- [Kagami](https://github.com/mekugi-harness/quality/tree/main/kagami) traces callers, finds unused code and suggests reusable
  helpers. Its CLI also checks what a change left behind. Analysis runs
  offline, with a Rust library for single snapshots.
- [Kantei](https://github.com/mekugi-harness/quality/tree/main/kantei) compares plans with the user's request and reviews Git diffs.
  Its embedded Kagami analysis can preview diff coverage and supporting
  evidence without credentials.
- [Togi](https://github.com/mekugi-harness/quality/tree/main/togi) checks a built Storybook or web app for layout defects.
  Run it directly against a trusted build.

## Install

Each [release](https://github.com/mekugi-harness/quality/releases) includes all three commands in one archive for Linux
x86-64 or arm64 (glibc). With [Mise](https://mise.jdx.dev/), install them for your account:

```sh
mise use -g github:mekugi-harness/quality@latest
```

If Mise skips a new release because of its minimum release age, wait
for it to become eligible or select an exact version, such as
`mise use -g github:mekugi-harness/quality@0.15.0`. If you used the
separate releases, remove their Mise entries so only one copy of each
command is on your `PATH`.

For manual installs, download the tarball and matching `.sha256` to an
empty directory. Verify and extract it there, then put the commands
you want on `PATH`.

```sh
sha256sum -c quality-*.tar.gz.sha256 && tar -xzf quality-*.tar.gz
```

To build a single command from source with stable Rust, specify its name:

```sh
cargo install --locked --git https://github.com/mekugi-harness/quality kagami
```

## Try it

From a Git checkout root, check what local edits left behind, audit the
whole project for unused code, or preview a review. None of these commands
sends code to a model.

```sh
kagami leftovers
kagami dead
kantei plan --working-tree
```

For a model review, install Bun and configure an OpenAI or Claude backend.
Run `kantei doctor` to check the prerequisites.

To check a trusted app build in `dist/`, install Bun and run:

```sh
togi check dist --source src
```

Togi executes the build's JavaScript. It does not require a browser.

## Contributing

A single workspace version and tag cover all commands. Each archive
contains `VERSIONS.txt`: a command that did not change keeps its previous
binary and `--version`. See [Contributing](https://github.com/mekugi-harness/quality/blob/main/CONTRIBUTING.md) for local checks, CI selection
and releases.

[MIT license](LICENSE)
