"""Exercise the public release inventory without building or publishing artifacts."""
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("stage-release-assets.py")
VERSION = "0.7.0-alpha.1"
TARGETS = (
    ("x86_64-apple-darwin", "darwin-x64"),
    ("aarch64-apple-darwin", "darwin-arm64"),
    ("x86_64-unknown-linux-musl", "linux-x64"),
    ("aarch64-unknown-linux-musl", "linux-arm64"),
    ("x86_64-pc-windows-msvc", "win32-x64"),
)


class StageAssets(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dist = Path(temporary.name) / "dist"
        self.out = Path(temporary.name) / "release"
        self.expected = set()
        for target, platform in TARGETS:
            folder = f"tokenfold-{target}"
            self.asset(folder, folder + (".exe" if platform.startswith("win32") else ""), checksum=True)
            self.asset(folder, f"{folder}.tar.gz", checksum=True)
            self.asset(f"sdk-native-{target.replace('-musl', '-gnu')}",
                       f"tokenfold-native-{platform}-{VERSION}.tgz", checksum=True)
        for arch in ("x86_64", "aarch64"):
            name = f"tokenfold-{VERSION}-anylinux-{arch}.AppImage"
            self.asset(f"tokenfold-anylinux-{arch}", name, checksum=True)
            self.asset(f"tokenfold-anylinux-{arch}", name + ".zsync")
        self.asset("sbom", "tokenfold-sboms.tar.gz")
        self.write_bundle()

    def write_bundle(self, *, version=VERSION, bad_checksum=False):
        bundle = self.dist / "sbom/tokenfold-sboms.tar.gz"
        inventories = []
        with tarfile.open(bundle, "w:gz") as archive:
            def add(name, data):
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                archive.addfile(entry, io.BytesIO(data))

            for target, _ in TARGETS:
                for binary in ("tokenfold", "tokenfold-proxy"):
                    file = f"{binary}-{target}.cdx.json"
                    data = f"fixture:{file}".encode()
                    add(file, data)
                    digest = "0" * 64 if bad_checksum else hashlib.sha256(data).hexdigest()
                    inventories.append({"binary": binary, "target": target, "file": file, "sha256": digest})
            add("index.json", json.dumps({"version": version, "inventories": inventories}).encode())

    def asset(self, folder, name, *, checksum=False):
        path = self.dist / folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        data = f"fixture:{name}".encode()
        path.write_bytes(data)
        self.expected.add(name)
        if checksum:
            path.with_name(name + ".sha256").write_text(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
            self.expected.add(name + ".sha256")

    def run_stage(self):
        return subprocess.run([sys.executable, SCRIPT, VERSION, self.dist, self.out],
                              capture_output=True, text=True, check=False)

    def test_stages_exact_public_inventory(self):
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.expected), 37)
        self.assertEqual({p.name for p in self.out.iterdir()}, self.expected)
        for path in self.out.iterdir():
            self.assertEqual(path.read_bytes(), next(self.dist.glob(f"*/{path.name}")).read_bytes())

    def test_rejects_a_missing_appimage_updater(self):
        next(self.dist.glob("*/*.zsync")).unlink()
        self.assert_refused("missing")

    def test_rejects_unexpected_files_duplicates_and_directories(self):
        path = self.dist / "sbom" / "nested"
        path.mkdir()
        self.assert_refused("unexpected")
        path.rmdir()
        for name in ("extra.cdx.json", "tokenfold-x86_64-apple-darwin"):
            path = self.dist / "sbom" / name
            path.write_text("not allowed")
            self.assert_refused("unexpected")
            path.unlink()

    def test_rejects_mismatched_digest_or_sidecar_filename(self):
        sidecar = next(self.dist.glob("sdk-native-*/*.sha256"))
        original = sidecar.read_text()
        sidecar.write_text(original.replace(sidecar.stem, "wrong.tgz"))
        self.assert_refused("sidecar")
        sidecar.write_text(original)
        sidecar.with_suffix("").write_text("wrong bytes")
        self.assert_refused("checksum")

    def test_rejects_corrupt_wrong_version_or_mismatched_sbom_bundle(self):
        (self.dist / "sbom/tokenfold-sboms.tar.gz").write_text("not a gzip archive")
        self.assert_refused("SBOM bundle")
        self.write_bundle(version="0.6.2")
        self.assert_refused("SBOM bundle version")
        self.write_bundle(bad_checksum=True)
        self.assert_refused("SBOM checksum mismatch")

    def assert_refused(self, explanation):
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(explanation, result.stderr)
        self.assertFalse(self.out.exists(), "do not stage any output until validation passes")


if __name__ == "__main__":
    unittest.main()
