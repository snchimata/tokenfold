"""Verify the SBOM bundle names, scope and integrity index without Cargo builds."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("bundle-release-sboms.py")
TARGETS = ("aarch64-unknown-linux-musl", "x86_64-pc-windows-msvc")


class BundleSboms(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "Cargo.toml").write_text('[workspace.package]\nversion = "0.7.0"\n')
        self.bundle = self.root / "tokenfold-sboms.tar.gz"
        for target in TARGETS:
            for package, binary in (("tokenfold-cli", "tokenfold"), ("tokenfold-proxy", "tokenfold-proxy")):
                path = self.root / "crates" / package / f"{binary}_bin_{target}.cdx.json"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(json.dumps({
                    "bomFormat": "CycloneDX",
                    "metadata": {"component": {"name": binary, "version": "0.7.0", "type": "application"},
                                 "properties": [{"name": "cdx:rustc:sbom:target:triple", "value": target}]},
                    "components": [
                        {"name": "tokenfold-core", "version": "0.7.0",
                         "purl": "pkg:cargo/tokenfold-core@0.7.0?download_url=file://../tokenfold-core"},
                        {"name": "fixture-dep", "version": "1.2.3", "purl": "pkg:cargo/fixture-dep@1.2.3",
                         "licenses": [{"expression": "MIT OR Apache-2.0"}]},
                        {"name": "undeclared", "version": "1.0.0", "purl": "pkg:cargo/undeclared@1.0.0"},
                    ],
                }))

    def run_bundle(self):
        return subprocess.run([sys.executable, SCRIPT, self.bundle, *TARGETS], cwd=self.root,
                              capture_output=True, text=True, check=False)

    def test_notice_review_requires_matching_sources_and_checks_nested_files(self):
        from release_sboms import check_notices

        row = {"name": "dep", "version": "1.0.0", "purl": "pkg:cargo/dep@1.0.0"}
        package = dict(row, manifest_path=str(self.root / "Cargo.toml"),
                       source="registry+https://github.com/rust-lang/crates.io-index")
        with self.assertRaisesRegex(ValueError, "locked source"):
            check_notices([row], [dict(package, version="1.1.0")])
        check_notices([row], [package])
        (self.root / "crates" / "Notice.txt").write_text("attribution")
        with self.assertRaisesRegex(ValueError, "review third-party notice"):
            check_notices([row], [package])

    def test_contains_only_named_binary_sboms_and_index(self):
        extra = self.root / "crates/tokenfold-cli/extra.cdx.json"
        extra.write_text("not a release inventory")
        result = self.run_bundle()
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.bundle) as bundle:
            index = json.load(bundle.extractfile("index.json"))
            entries = index["inventories"]
            expected = {(binary, target) for target in TARGETS for binary in ("tokenfold", "tokenfold-proxy")}
            self.assertEqual({(e["binary"], e["target"]) for e in entries}, expected)
            self.assertEqual(len(entries), len(expected))
            self.assertEqual(set(bundle.getnames()), {"index.json", *(e["file"] for e in entries)})
            inventory_files = sorted(e["file"] for e in entries)
            self.assertEqual(index["third_party_licenses"], [
                {"name": "fixture-dep", "version": "1.2.3", "purl": "pkg:cargo/fixture-dep@1.2.3",
                 "declared": [{"expression": "MIT OR Apache-2.0"}], "inventories": inventory_files},
                {"name": "undeclared", "version": "1.0.0", "purl": "pkg:cargo/undeclared@1.0.0",
                 "declared": [], "inventories": inventory_files},
            ])
            for entry in entries:
                raw = bundle.extractfile(entry["file"]).read()
                self.assertEqual(hashlib.sha256(raw).hexdigest(), entry["sha256"])
                self.assertEqual(json.loads(raw)["metadata"]["component"]["name"], entry["binary"])

    def test_refuses_swapped_or_missing_sbom_before_writing_bundle(self):
        proxy = next((self.root / "crates/tokenfold-proxy").glob("*.cdx.json"))
        proxy.write_text(proxy.read_text().replace('"tokenfold-proxy"', '"tokenfold"'))
        result = self.run_bundle()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("incorrect SBOM identity", result.stderr)
        self.assertFalse(self.bundle.exists())
        proxy.unlink()
        result = self.run_bundle()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(proxy.name, result.stderr)
        self.assertFalse(self.bundle.exists())

    def test_rejects_ambiguous_declarations_before_writing_bundle(self):
        proxy = next((self.root / "crates/tokenfold-proxy").glob("*.cdx.json"))
        inventory = proxy.read_text()
        for declaration in (
            '{}',
            '[{"expression": "MIT", "license": {"id": "Apache-2.0"}}]',
            '[{"license": {"id": "MIT", "name": "Apache License"}}]',
            '[{"expression": "MIT", "expression": "Apache-2.0"}]',
        ):
            with self.subTest(declaration=declaration):
                proxy.write_text(inventory.replace('[{"expression": "MIT OR Apache-2.0"}]', declaration))
                result = self.run_bundle()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("invalid declared license" if declaration.count('"expression"') < 2
                              else "duplicate JSON key", result.stderr)
                self.assertFalse(self.bundle.exists())

    def test_rejects_unrecognized_local_packages_with_tokenfold_prefix(self):
        proxy = next((self.root / "crates/tokenfold-proxy").glob("*.cdx.json"))
        proxy.write_text(proxy.read_text().replace("fixture-dep", "tokenfold-external").replace(
            "tokenfold-external@1.2.3", "tokenfold-external@1.2.3?download_url=file://../external"))
        result = self.run_bundle()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected non-workspace local package", result.stderr)
        self.assertFalse(self.bundle.exists())

    def test_refuses_same_binary_under_the_wrong_target_filename(self):
        directory = self.root / "crates/tokenfold-proxy"
        linux, windows = (directory / f"tokenfold-proxy_bin_{target}.cdx.json" for target in TARGETS)
        windows.write_bytes(linux.read_bytes())
        result = self.run_bundle()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("incorrect SBOM target", result.stderr)
        self.assertFalse(self.bundle.exists())


if __name__ == "__main__":
    unittest.main()
