"""Select checks and binaries from a Git range and Cargo's resolved dependencies."""

import argparse
import json
import subprocess
import tomllib
from pathlib import Path


def git(*args):
    return subprocess.check_output(["git", *args]).decode(errors="surrogateescape")


def graph(lock):
    # Cargo.lock shortens dependency references when names/versions are unique.
    # Compare resolved edges, not those spellings or the local release number.
    aliases = {}
    nodes = {}
    for pkg in lock["package"]:
        name = pkg["name"]
        version = f"{name} {pkg['version']}"
        key = f"{version} ({pkg['source']})" if "source" in pkg else name
        nodes[key] = pkg
        for label in (name, version, key):
            aliases[label] = key

    result = {}
    for key, pkg in nodes.items():
        deps = frozenset(aliases[d] for d in pkg.get("dependencies", []))
        result[key] = pkg.get("checksum"), deps
    return result


def closure(packages, root):
    reachable = set()
    todo = [root]
    while todo:
        key = todo.pop()
        if key not in reachable:
            reachable.add(key)
            todo.extend(packages[key][1])
    return reachable


def changed_paths(base):
    if not base:
        return None
    roots = git("ls-tree", "--name-only", base, "--", "Cargo.toml", "Cargo.lock")
    if len(roots.splitlines()) != 2:
        return None
    # Include both owners of a move, as well as tracked local edits for just plan.
    return git("diff", "--no-renames", "--name-only", "-z", base, "--").split("\0")[:-1]


def select(base):
    manifest = tomllib.loads(Path("Cargo.toml").read_text())
    workspace = manifest["workspace"]
    version = workspace["package"].pop("version")
    members = set(workspace["members"])
    tools = {m for m in members if Path(m, "src/main.rs").is_file()}
    lock = tomllib.loads(Path("Cargo.lock").read_text())
    local = {p["name"]: p["version"] for p in lock["package"] if "source" not in p}
    if any(local.get(m) != version for m in members):
        raise SystemExit("Cargo.lock is out of sync; run cargo update --workspace")

    check = set()
    build = set()
    changed = set()
    packages = graph(lock)
    if base and base.strip("0"):
        base = git("rev-parse", "--verify", "--end-of-options", f"{base}^{{commit}}").strip()
    else:
        base = None
    paths = changed_paths(base)
    if paths is None:
        changed.update(members)
        paths = []

    if "Cargo.lock" in paths:
        previous = graph(tomllib.loads(git("show", f"{base}:Cargo.lock")))
        changed.update(key for key in packages if packages[key] != previous.get(key))

    if "Cargo.toml" in paths:
        previous = tomllib.loads(git("show", f"{base}:Cargo.toml"))
        previous["workspace"]["package"].pop("version")
        old = previous["workspace"].pop("dependencies", {})
        new = workspace.pop("dependencies", {})
        deps = {d for d in old.keys() | new.keys() if old.get(d) != new.get(d)}
        for member in members:
            crate = tomllib.loads(Path(member, "Cargo.toml").read_text())
            if deps.intersection(crate.get("dependencies", {})):
                changed.add(member)
        if manifest != previous:
            changed.update(members)

    for path in paths:
        owner, _, name = path.partition("/")
        if path in ("Cargo.toml", "Cargo.lock"):
            continue
        if owner in members:
            if (
                name.startswith(("tests/", "examples/", "benches/", "tools/"))
                or name.endswith((".test.ts", "tsconfig.json"))
                or path == "togi/src/fixtures.rs"
            ):
                check.add(owner)
            elif name == "src/main.rs":
                build.add(owner)  # A binary entry point isn't part of its library.
            elif not name.startswith(("docs/", ".github/")) and name not in (
                "README.md", "CONTRIBUTING.md", ".kagami.toml.example"
            ):
                changed.add(owner)
        elif path == ".bun-version":
            check.update({"kantei", "togi"})
        elif owner not in (".github", "ci", "docs", ".gitignore", "justfile", "LICENSE"):
            if not path.endswith(".md"):
                changed.update(members)

    for member in members:
        if changed.intersection(closure(packages, member)):
            check.add(member)
            if member in tools:
                build.add(member)
    return {
        "check": sorted(check | build),
        "build": sorted(build),
        "tools": sorted(tools),
        "tag": f"v{version}",
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", nargs="?", help="base commit; omit for all packages")
    print(json.dumps(select(parser.parse_args().base)))
