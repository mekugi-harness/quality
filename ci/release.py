"""Build affected commands natively and ship one complete archive per target."""

import argparse
import hashlib
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

from plan import select


def checksum(archive):
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return f"{digest}  {archive.name}\n"


def reuse(archive, tools, stage):
    if Path(f"{archive}.sha256").read_text() != checksum(archive):
        raise SystemExit(f"Checksum mismatch: {archive.name}")
    root = archive.name.removesuffix(".tar.gz")
    with tarfile.open(archive, "r:gz") as tar:
        for tool in tools:
            member = tar.getmember(f"{root}/{tool}")
            if not member.isfile():
                raise SystemExit(f"Expected a regular file: {member.name}")
            with tar.extractfile(member) as src, (stage / tool).open("wb") as dst:
                shutil.copyfileobj(src, dst)
            (stage / tool).chmod(0o755)


def package(plan, target, binaries, previous):
    dist = Path("dist")
    dist.mkdir(exist_ok=True)
    name = f"quality-{plan['tag']}-{target}"
    archive = dist / f"{name}.tar.gz"
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / name
        stage.mkdir()
        unchanged = set(plan["tools"]) - set(plan["build"])
        if unchanged:
            reuse(previous, unchanged, stage)
        for tool in plan["build"]:
            shutil.copy2(binaries / tool, stage)

        versions = []
        for tool in plan["tools"]:
            version = subprocess.check_output([stage / tool, "--version"], text=True).strip()
            if tool in plan["build"] and version != f"{tool} {plan['tag'][1:]}":
                raise SystemExit(f"Unexpected {tool} version: {version}")
            versions.append(version)
            print(version, "(reused)" if tool in unchanged else "(built)")
        (stage / "VERSIONS.txt").write_text("\n".join(versions) + "\n")
        for doc in ("LICENSE", "README.md"):
            shutil.copy2(doc, stage)
        with tarfile.open(archive, "w:gz", compresslevel=6) as tar:
            tar.add(stage, arcname=name)
    Path(f"{archive}.sha256").write_text(checksum(archive))
    return archive


def release(tag, target, previous):
    plan = select(previous)
    if tag != plan["tag"]:
        raise SystemExit(f"Tag {tag} does not match workspace {plan['tag']}")
    if plan["build"]:
        subprocess.run([
            "cargo", "build", "--locked", "--release", "--target", target,
            "--target-dir", "target", *[f"--package={p}" for p in plan["build"]],
        ], check=True)

    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / f"quality-{previous}-{target}.tar.gz"
        if plan["build"] != plan["tools"]:
            subprocess.run([
                "gh", "release", "download", previous, "--dir", tmp,
                "--pattern", archive.name, "--pattern", f"{archive.name}.sha256",
            ], check=True)
        package(plan, target, Path("target") / target / "release", archive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag")
    parser.add_argument("target")
    parser.add_argument("previous", nargs="?", help="previous published release tag")
    args = parser.parse_args()
    release(args.tag, args.target, args.previous)
