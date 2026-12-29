import contextlib
import hashlib
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest

from release import package
from test_plan import ROOT, TOOLS


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(contextlib.chdir(tmp))
        for doc in ("LICENSE", "README.md"):
            Path(doc).write_text(doc)
        self.binaries = Path("release")
        self.binaries.mkdir()

    def build(self, version, tools, previous=None):
        for tool in tools:
            path = self.binaries / tool
            path.write_text(f'#!/bin/sh\ntest "$1" = --version && echo {tool} {version}\n')
            path.chmod(0o755)
        plan = {"tools": TOOLS, "build": tools, "tag": "v" + version}
        result = package(plan, "native", self.binaries, previous)
        for tool in tools:
            (self.binaries / tool).unlink()
        return result

    def test_complete_archive_when_only_one_binary_changed(self):
        first = self.build("1.0.0", TOOLS)
        second = self.build("1.1.0", ["togi"], first)
        digest = hashlib.sha256(second.read_bytes()).hexdigest()
        self.assertEqual(Path(f"{second}.sha256").read_text(), f"{digest}  {second.name}\n")
        with tarfile.open(first) as old, tarfile.open(second) as new:
            for tool in ("kagami", "kantei"):
                member = new.getmember(f"quality-v1.1.0-native/{tool}")
                self.assertTrue(member.mode & 0o111)
                self.assertEqual(
                    new.extractfile(member).read(),
                    old.extractfile(f"quality-v1.0.0-native/{tool}").read(),
                )
            versions = new.extractfile("quality-v1.1.0-native/VERSIONS.txt").read()
            self.assertEqual(versions, b"kagami 1.0.0\nkantei 1.0.0\ntogi 1.1.0\n")

    def test_rejects_damaged_previous_archive_before_reuse(self):
        first = self.build("1.0.0", TOOLS)
        first.write_bytes(b"bad download")
        with self.assertRaisesRegex(SystemExit, "Checksum mismatch"):
            self.build("1.1.0", [], first)
        self.assertFalse(Path("dist/quality-v1.1.0-native.tar.gz").exists())

    def test_tag_must_match_workspace_before_build(self):
        result = subprocess.run(
            [sys.executable, "ci/release.py", "v0.invalid", "native"],
            cwd=ROOT, capture_output=True, text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match workspace", result.stderr)
