"""Exercise the public pin check with Cargo.lock-shaped inputs."""

import json
import pathlib
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
MANIFEST = json.loads((ROOT / "docs/adoption/consumer-compatibility.json").read_text())
URL = "https://example.invalid/runtrell.git"
COMMIT = "a" * 40


def package(name, source, version=MANIFEST["release"]):
    return f'[[package]]\nname = "{name}"\nversion = "{version}"\n{source}\n'


class ConsumerPin(unittest.TestCase):
    def check_pin(self, lock, *required):
        with tempfile.TemporaryDirectory() as directory:
            lock_path = pathlib.Path(directory) / "Cargo.lock"
            lock_path.write_text("version = 4\n" + lock, encoding="utf-8")
            return subprocess.run(
                [sys.executable, ROOT / "tools/check-consumer-pin.py", lock_path, URL, COMMIT, *required],
                capture_output=True,
                text=True,
                check=False,
            )

    def test_manifest_matches_workspace_release(self):
        workspace = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]
        self.assertEqual(MANIFEST["release"], workspace["package"]["version"])
        crates = []
        for member in workspace["members"]:
            member_manifest = tomllib.loads((ROOT / member / "Cargo.toml").read_text())
            if member_manifest["package"].get("publish") is not False:
                crates.append(member_manifest["package"]["name"])
        self.assertEqual(sorted(MANIFEST["crates"]), sorted(crates))
        postgres = (ROOT / "crates/runtrell-postgres/src/lib.rs").read_text()
        self.assertIn(f"const SCHEMA_VERSION: i32 = {MANIFEST['postgres_schema']};", postgres)

    def test_matching_git_pin(self):
        source = f'source = "git+{URL}?rev={COMMIT}#{COMMIT}"'
        result = self.check_pin(package("runtrell", source) + package("runtrell-postgres", source), "runtrell")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Verified", result.stdout)

    def test_per_crate_source_commit_and_version_must_match(self):
        source = f'source = "git+{URL}?rev={COMMIT}#{COMMIT}"'
        for peer in (
            package("runtrell-postgres", ""),
            package("runtrell-postgres", 'source = "registry+https://index.crates.io/"'),
            package("runtrell-postgres", f'source = "git+{URL}#{"b" * 40}"'),
            package("runtrell-postgres", f'source = "git+{URL}/fork#{COMMIT}"'),
            package("runtrell-postgres", source, "0.0.0"),
        ):
            with self.subTest(peer=peer):
                result = self.check_pin(package("runtrell", source) + peer, "runtrell")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("runtrell-postgres", result.stderr)

    def test_required_crate_must_exist_without_duplicates(self):
        source = f'source = "git+{URL}#{COMMIT}"'
        single = package("runtrell", source)
        for lock, required in ((single, "runtrell-postgres"), (single * 2, "runtrell")):
            with self.subTest(required=required):
                result = self.check_pin(lock, required)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(required, result.stderr)


if __name__ == "__main__":
    unittest.main()
