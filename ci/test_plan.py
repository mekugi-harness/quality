"""Exercise the same Git diff and JSON boundary as Actions, without building Rust."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[1]
TOOLS = ["kagami", "kantei", "togi"]
MEMBERS = TOOLS + ["togi-report"]


class PlanTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name)
        self.env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        self.git("init", "-q")
        self.git("config", "user.name", "CI")
        self.git("config", "user.email", "ci@example.org")
        for name in ("Cargo.toml", "Cargo.lock"):
            shutil.copy(ROOT / name, self.repo)
        for member in MEMBERS:
            (self.repo / member).mkdir()
            shutil.copy(ROOT / member / "Cargo.toml", self.repo / member)
            self.touch(f"{member}/src/{'main' if member in TOOLS else 'lib'}.rs")
        self.touch("kagami/src/lib.rs")
        self.git("commit", "-qm", "base")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.repo, env=self.env, check=True)

    def touch(self, path):
        file = self.repo / path
        file.parent.mkdir(parents=True, exist_ok=True)
        with file.open("a") as stream:
            stream.write("new\n")
        self.git("add", ".")

    def plan(self, base="HEAD"):
        result = subprocess.check_output(
            [sys.executable, ROOT / "ci/plan.py", base], cwd=self.repo, env=self.env
        )
        return json.loads(result)

    def expect(self, build, check=None, base="HEAD"):
        selection = self.plan(base)
        self.assertEqual(selection["build"], build)
        self.assertEqual(selection["check"], build if check is None else check)

    def test_first_push_and_unchanged(self):
        self.expect(TOOLS, MEMBERS, "0" * 40)
        self.expect(TOOLS, MEMBERS, "")
        self.expect([])

    def test_docs_and_ci_need_no_compiler(self):
        for path in ("README.md", "kagami/docs/spec.md", ".github/workflows/ci.yml"):
            self.touch(path)
        self.expect([])

    def test_tests_and_examples_only_check_their_owner(self):
        for path in ("togi/src/fixtures.rs", "kantei/runtime/provider.test.ts",
                     "kagami/tests/cli.rs", "kagami/examples/example.rs"):
            self.touch(path)
        self.expect([], TOOLS)

    def test_binary_vs_library(self):
        self.touch("kagami/src/main.rs")
        self.expect(["kagami"])
        self.touch("kagami/src/graph/mod.rs")
        self.expect(["kagami", "kantei"])

    def test_schema_only_rebuilds_togi(self):
        self.touch("togi-report/src/lib.rs")
        self.expect(["togi"], ["togi", "togi-report"])

    def test_embedded_runtimes_and_git_range(self):
        self.touch("togi/runtime/dist/snapshot.js")
        self.git("commit", "-qm", "worker")
        self.expect(["togi"], base="HEAD^")
        self.touch("kantei/runtime/main.ts")
        self.expect(["kantei"])
        self.expect(["kantei", "togi"], base="HEAD^")

    def test_move_checks_old_and_new_owners(self):
        self.git("mv", "kagami/src/lib.rs", "togi/src/moved.rs")
        self.expect(TOOLS)

    def test_shared_dependency_setting_selects_direct_and_indirect_users(self):
        file = self.repo / "Cargo.toml"
        file.write_text(file.read_text().replace('rayon = "', 'rayon = "='))
        # Only Kagami and Togi inherit rayon, but Kantei embeds Kagami.
        self.expect(TOOLS)

    def test_lock_only_change_follows_transitive_consumers(self):
        file = self.repo / "Cargo.lock"
        lock = file.read_text()
        # Both tools use time, but only Kantei uses Tokio.
        for name, consumers in (
            ("deranged", ["kagami", "kantei"]),
            ("tokio-macros", ["kantei"]),
        ):
            with self.subTest(package=name):
                dep = next(p for p in tomllib.loads(lock)["package"] if p["name"] == name)
                file.write_text(lock.replace(dep["checksum"], "0" * 64))
                self.expect(consumers)

    def test_version_only_bump_is_not_a_rebuild(self):
        manifest = self.repo / "Cargo.toml"
        version = tomllib.loads(manifest.read_text())["workspace"]["package"]["version"]
        subprocess.run([sys.executable, ROOT / "ci/bump.py", "99.0.0"], cwd=self.repo, check=True)
        file = self.repo / "Cargo.lock"
        contents = file.read_text()
        for member in MEMBERS:
            section = f'name = "{member}"\nversion = '
            contents = contents.replace(f'{section}"{version}"', f'{section}"99.0.0"')
        file.write_text(contents)
        self.assertEqual(self.plan()["tag"], "v99.0.0")
        self.expect([])
        self.touch("togi/src/rules.rs")
        self.expect(["togi"])
