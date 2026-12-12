"""Exercise the native-addon release handoff without GitHub or npm access."""
import hashlib
import io
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("native-addon-handoff.py")
REPO = "snchimata/tokenfold"
VERSION = "0.7.0-beta.1"
COMMIT = "a" * 40
RUN_ID = 123456
ADDONS = {
    "sdk-native-aarch64-apple-darwin": "darwin-arm64",
    "sdk-native-x86_64-apple-darwin": "darwin-x64",
    "sdk-native-aarch64-unknown-linux-gnu": "linux-arm64",
    "sdk-native-x86_64-unknown-linux-gnu": "linux-x64",
    "sdk-native-aarch64-unknown-linux-musl": "linux-arm64-musl",
    "sdk-native-x86_64-unknown-linux-musl": "linux-x64-musl",
    "sdk-native-x86_64-pc-windows-msvc": "win32-x64",
}


class NativeHandoff(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.temp = Path(temporary.name)
        self.run_metadata = {
            "id": RUN_ID, "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO},
            "path": ".github/workflows/release.yml", "event": "push", "head_branch": f"v{VERSION}",
            "head_sha": COMMIT, "status": "completed", "conclusion": "success",
        }
        self.artifacts = [
            {"id": number, "name": name, "expired": False,
             "expires_at": (datetime.now(timezone.utc) + timedelta(days=1)).isoformat()}
            for number, name in enumerate(ADDONS, 101)
        ]
        self.receipt = f"{RUN_ID}:101,102,103,104,105,106,107"

    def command(self, action, *args):
        pages = self.temp / "artifacts.json"
        # GitHub CLI --paginate --slurp returns one list object per page.
        pages.write_text(json.dumps([{"artifacts": self.artifacts[:3]}, {"artifacts": self.artifacts[3:]}]))
        run = self.temp / "run.json"
        run.write_text(json.dumps(self.run_metadata))
        details = {"pin": [RUN_ID, pages], "select": [self.receipt, REPO, VERSION, COMMIT, run, pages]}
        return subprocess.run([sys.executable, SCRIPT, action, *map(str, details.get(action, args))],
                              capture_output=True, text=True, check=False)

    def test_pins_exact_ids_and_never_substitutes_a_rebuilt_artifact(self):
        result = self.command("pin")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), self.receipt)
        result = self.command("select")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "101,102,103,104,105,106,107")
        self.artifacts.append(dict(self.artifacts[0], id=999))  # same name does not alter the pin
        result = self.command("select")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "101,102,103,104,105,106,107")
        self.artifacts.pop(0)
        self.assert_refused(self.command("select"), "pinned artifact ID")

    def test_requires_musl_artifact_ids_as_well_as_the_original_five(self):
        self.receipt = f"{RUN_ID}:101,102,103,104,107"
        self.assert_refused(self.command("select"), "expected 7")
        self.artifacts = [item for item in self.artifacts if not item["name"].endswith("-musl")]
        self.assert_refused(self.command("pin"), "missing or unexpected")

    def test_rejects_wrong_run_tag_commit_or_workflow(self):
        for key, bad in (("event", "workflow_dispatch"), ("id", 123), ("path", ".github/workflows/ci.yml"),
                         ("head_branch", "v0.6.2"), ("head_sha", "b" * 40), ("conclusion", "failure"),
                         ("status", "in_progress"),
                         ("head_repository", {"full_name": "someone/tokenfold"})):
            with self.subTest(key=key):
                original = self.run_metadata[key]
                self.run_metadata[key] = bad
                self.assert_refused(self.command("select"), "release run")
                self.run_metadata[key] = original

    def test_rejects_expired_and_duplicate_artifacts(self):
        self.artifacts[0]["expired"] = True
        self.assert_refused(self.command("select"), "expired")
        self.artifacts[0]["expired"] = False
        self.artifacts[0]["expires_at"] = "2000-01-01T00:00:00Z"
        self.assert_refused(self.command("select"), "expired")
        self.artifacts[0]["expires_at"] = self.artifacts[1]["expires_at"]
        self.artifacts.append(dict(self.artifacts[0], id=999))
        self.assert_refused(self.command("pin"), "duplicate")
        self.artifacts.pop()
        self.receipt = self.receipt.replace("105", "104")
        self.assert_refused(self.command("select"), "unique artifact IDs")

    def archive(self, path, platform, **overrides):
        host, cpu, *variant = platform.split("-")
        package = {"name": f"@tokenfold/native-{platform}", "version": VERSION,
                   "main": "tokenfold.node", "os": [host], "cpu": [cpu]}
        if host == "linux":
            package["libc"] = variant or ["glibc"]
        package.update(overrides)
        with tarfile.open(path, "w:gz") as archive:
            for name, data in (("package.json", json.dumps(package).encode()),
                               ("LICENSE", b"synthetic license"), ("tokenfold.node", b"synthetic addon")):
                member = tarfile.TarInfo(f"package/{name}")
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        path.with_name(path.name + ".sha256").write_text(f"{digest}  {path.name}\n")

    def make_downloads(self):
        source = self.temp / "downloaded"
        names = []
        for folder, platform in ADDONS.items():
            directory = source / folder
            directory.mkdir(parents=True)
            name = f"tokenfold-native-{platform}-{VERSION}.tgz"
            names.append(name)
            self.archive(directory / name, platform)
        return source, set(names)

    def test_copies_only_verified_tarballs_unchanged(self):
        source, names = self.make_downloads()
        output = self.temp / "npm-tarballs"
        victim = next(source.glob("*/*.tgz"))
        original = victim.read_bytes()
        victim.write_bytes(b"different artifact bytes")
        self.assert_refused(self.command("stage", VERSION, source, output), "checksum mismatch")
        self.assertFalse(output.exists())
        victim.write_bytes(original)
        extra = victim.parent / "unexpected.txt"
        extra.touch()
        self.assert_refused(self.command("stage", VERSION, source, output), "unexpected")
        self.assertFalse(output.exists())
        extra.unlink()
        result = self.command("stage", VERSION, source, output)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({file.name for file in output.iterdir()}, names)
        self.assertEqual((output / victim.name).read_bytes(), original)

    def test_rejects_wrong_embedded_npm_identity_even_with_a_matching_checksum(self):
        source, _ = self.make_downloads()
        platform = "linux-arm64-musl"
        path = source / "sdk-native-aarch64-unknown-linux-musl" / f"tokenfold-native-{platform}-{VERSION}.tgz"
        for number, override in enumerate(({"version": "0.6.2"}, {"libc": ["glibc"]}, {"cpu": ["x64"]})):
            with self.subTest(override=override):
                output = self.temp / f"npm-tarballs-{number}"
                self.archive(path, platform, **override)
                self.assert_refused(self.command("stage", VERSION, source, output), "npm package metadata")
                self.assertFalse(output.exists())

    def assert_refused(self, result, reason):
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(reason, result.stderr)


if __name__ == "__main__":
    unittest.main()
