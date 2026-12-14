"""Version checks use active source manifests, never a local model/archive."""
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ReleaseVersions(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location("versions", ROOT / "scripts/check-release-versions.py")
        self.module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.module)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        paths = [ROOT / "Cargo.toml", ROOT / "Cargo.lock", ROOT / "server.json", *ROOT.glob("crates/*/Cargo.toml"),
                 *ROOT.glob("crates/tokenfold-node/npm/*/package.json"),
                 ROOT / "packages/tokenfold/package.json", ROOT / "packages/tokenfold/package-lock.json",
                 ROOT / "crates/tokenfold-py/pyproject.toml",
                 ROOT / "packages/tokenfold-select-runtime/pyproject.toml",
                 ROOT / "packages/tokenfold-select-runtime/src/tokenfold_select_runtime/__init__.py"]
        self.paths = [path.relative_to(ROOT) for path in paths]
        for path in self.paths:
            dest = self.root / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / path, dest)
        self.version = self.module.check(self.root)
        runtime = self.root / "packages/tokenfold-select-runtime/pyproject.toml"
        self.python_version = tomllib.loads(runtime.read_text(encoding="utf8"))["project"]["version"]

    def test_active_only_and_drift(self):
        proxy = self.root / "crates/tokenfold-proxy/Cargo.toml"
        original = proxy.read_text()
        proxy.write_text(original.replace(f', version = "{self.version}"', '', 1))
        with self.assertRaisesRegex(AssertionError, "tokenfold-proxy"):
            self.module.check(self.root)
        proxy.write_text(original)
        manifest = self.root / "crates/tokenfold-node/npm/win32-x64/package.json"
        value = json.loads(manifest.read_text())
        value["version"] = "0.0.0"
        manifest.write_text(json.dumps(value))
        with self.assertRaises(AssertionError):
            self.module.check(self.root)

    def test_mcp_registry_metadata_detects_drift(self):
        descriptor = self.root / "server.json"
        npm = self.root / "packages/tokenfold/package.json"
        manifest = json.loads(npm.read_bytes())
        value = json.loads(descriptor.read_bytes())
        package = value["packages"][0]
        for obj, key, bad in ((manifest, "mcpName", None), (value, "name", "io.github.other/tokenfold"),
                              (value, "version", "0.0.0"), (package, "version", "0.0.0"),
                              (package, "identifier", "other"), (package, "transport", {"type": "sse"}),
                              (package, "runtimeHint", "node"), (package, "packageArguments", [])):
            with self.subTest(field=key, value=bad):
                original = obj[key]
                obj[key] = bad
                path, document = (npm, manifest) if obj is manifest else (descriptor, value)
                path.write_text(json.dumps(document), encoding="utf8")
                with self.assertRaisesRegex(AssertionError, "MCP"):
                    self.module.check(self.root)
                obj[key] = original
                path.write_text(json.dumps(document), encoding="utf8")

    def test_syncs_unpublished_npm_versions_without_reinstalling_dependencies(self):
        manifest_path = self.root / "packages/tokenfold/package.json"
        lock_path = manifest_path.with_name("package-lock.json")
        manifest = json.loads(manifest_path.read_bytes())
        expected = json.loads(lock_path.read_bytes())
        version = "0.7.0-beta.2" if self.version == "0.7.0-beta.1" else "0.7.0-beta.1"
        manifest["version"] = expected["version"] = expected["packages"][""]["version"] = version
        for name in manifest["optionalDependencies"]:
            manifest["optionalDependencies"][name] = version
            expected["packages"][""]["optionalDependencies"][name] = version
            expected["packages"]["node_modules/" + name]["version"] = version
        manifest_path.write_text(json.dumps(manifest), encoding="utf8")
        self.module.sync_npm_platform_lock(self.root)
        self.assertEqual(json.loads(lock_path.read_bytes()), expected)

    def test_sync_refuses_to_relabel_a_resolved_npm_binary(self):
        path = self.root / "packages/tokenfold/package-lock.json"
        lock = json.loads(path.read_bytes())
        name = next(iter(lock["packages"][""]["optionalDependencies"]))
        lock["packages"]["node_modules/" + name]["resolved"] = "https://example.invalid/old-package.tgz"
        original = json.dumps(lock).encode()
        path.write_bytes(original)
        with self.assertRaisesRegex(ValueError, "placeholder"):
            self.module.sync_npm_platform_lock(self.root)
        self.assertEqual(path.read_bytes(), original)

    def test_prerelease_uses_normalized_python_version_and_exact_runtime_extra(self):
        python = self.root / "crates/tokenfold-py/pyproject.toml"
        for semver, pep440 in (("0.7.0-alpha.0", "0.7.0a0"), ("0.7.0-alpha.1", "0.7.0a1"),
                               ("0.7.0-beta.2", "0.7.0b2"),
                               ("0.7.0-rc.3", "0.7.0rc3")):
            with self.subTest(tag=semver):
                for path in self.paths:
                    is_runtime = path.parts[:2] == ("packages", "tokenfold-select-runtime")
                    current, version = (self.python_version, pep440) if is_runtime else (self.version, semver)
                    text = (ROOT / path).read_text(encoding="utf8")
                    (self.root / path).write_text(text.replace(f'"{current}"', f'"{version}"'), encoding="utf8")
                manifest = python.read_text(encoding="utf8")
                old = next(line for line in manifest.splitlines() if line.startswith("select = "))
                pinned = f'select = ["tokenfold-select-runtime=={pep440}"]'
                python.write_text(manifest.replace(old, pinned), encoding="utf8")
                self.assertEqual(self.module.check(self.root), semver)
                python.write_text(manifest.replace(old, 'select = ["tokenfold-select-runtime>=0.7.0,<0.8.0"]'),
                                  encoding="utf8")
                with self.assertRaisesRegex(AssertionError, "Python select extra"):
                    self.module.check(self.root)


if __name__ == "__main__":
    unittest.main()
