set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

# Run all checks, or choose one workspace package.
check package="": (runtime-check package) (fmt-check package) (lint package) (test package)
    if [[ -z {{quote(package)}} ]]; then python3 -m unittest discover -s ci; fi

# Show what CI would check and a release would rebuild since a commit.
plan base:
    python3 ci/plan.py {{quote(base)}}

runtime-check package="":
    if [[ -z {{quote(package)}} || {{quote(package)}} == kantei ]]; then \
        (cd kantei && bun install --frozen-lockfile && bun run check && bun test runtime/); \
    fi
    if [[ -z {{quote(package)}} || {{quote(package)}} == togi ]]; then just bundle-check; fi

fmt-check package="":
    cargo fmt {{if package == "" { "--all" } else { "-p " + quote(package) }}} --check

fmt:
    cargo fmt --all

lint package="":
    cargo clippy --locked {{if package == "" { "--workspace" } else { "-p " + quote(package) }}} --all-targets -- -D warnings

test package="":
    cargo nextest run --locked {{if package == "" { "--workspace" } else { "-p " + quote(package) }}}
    if [[ -z {{quote(package)}} || {{quote(package)}} == kagami ]]; then cargo test --locked --doc -p kagami; fi

# Set the suite version and refresh only workspace entries in Cargo.lock.
bump version:
    python3 ci/bump.py {{quote(version)}}
    cargo update --workspace

# Build the committed runtime bundles into optimized binaries.
build package="":
    cargo build --locked --release {{if package == "" { "--workspace" } else { "-p " + quote(package) }}}

# Install a single command from this checkout.
install package:
    cargo install --locked --path {{quote(package)}}

# Rebuild Togi's embedded JavaScript worker.
bundle:
    cd togi/runtime && bun install --frozen-lockfile && bun run check && bun run build

bundle-check: bundle
    git diff --exit-code -- togi/runtime/dist

# Profile in-memory analysis of a trusted Git checkout.
profile-sources root=".":
    KAGAMI_PROFILE=1 cargo run --locked -p kagami --release --no-default-features --example profile_sources -- {{quote(root)}}

# Analyze this workspace with the local Kagami binary.
self-check:
    cargo run --locked -p kagami -- --no-cache blast-radius kagami/src/main.rs main
    cargo run --locked -p kagami -- --no-cache dead
    cargo run --locked -p kagami -- --no-cache similar

# Compare layout to Chromium in a project with Playwright installed.
[no-cd]
fidelity dump build:
    bun {{quote(justfile_directory() / 'togi/tools/fidelity.ts')}} {{quote(dump)}} {{quote(build)}}

# Outline findings in Chromium.
[no-cd]
shots findings dump build out:
    bun {{quote(justfile_directory() / 'togi/tools/shots.ts')}} {{quote(findings)}} {{quote(dump)}} {{quote(build)}} {{quote(out)}}
