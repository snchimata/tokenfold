"""Offline tests of the Python registry handoff; no build tools or credentials."""
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile


SCRIPT = Path(__file__).with_name("stage_python_distributions.py")
TAGS = {
    "x86_64-pc-windows-msvc": "win_amd64",
    "x86_64-apple-darwin": "macosx_10_12_x86_64",
    "aarch64-apple-darwin": "macosx_11_0_arm64",
    "x86_64-unknown-linux-gnu": "manylinux_2_17_x86_64.manylinux2014_x86_64",
    "aarch64-unknown-linux-gnu": "manylinux2014_aarch64.manylinux_2_17_aarch64",
    "x86_64-unknown-linux-musl": "musllinux_1_2_x86_64",
    "aarch64-unknown-linux-musl": "musllinux_1_2_aarch64",
}


class StagePython(unittest.TestCase):
    def fixture(self, version="0.7.0b1"):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name) / "input"
        self.output = Path(temp.name) / "output"
        self.expected = {}
        for target, tag in TAGS.items():
            self.package(target, version, f"-cp311-abi3-{tag}.whl")
        self.package("sdist", version, ".tar.gz")
        self.package("runtime", version, ".tar.gz")
        self.package("runtime", version, "-py3-none-any.whl")

    def package(self, target, version, suffix, identity=None):
        folder = self.source / f"python-{target}"
        folder.mkdir(parents=True, exist_ok=True)
        project = "tokenfold-select-runtime" if target == "runtime" else "tokenfold"
        stem = f"{project.replace('-', '_')}-{version}"
        path = folder / (stem + suffix)
        raw = f"Name: {identity or project}\nVersion: {version}\n\nfixture".encode()
        if suffix == ".tar.gz":
            with tarfile.open(path, "w:gz") as archive:
                item = tarfile.TarInfo(f"{stem}/PKG-INFO")
                item.size = len(raw)
                archive.addfile(item, io.BytesIO(raw))
        else:
            with zipfile.ZipFile(path, "w") as archive:
                archive.writestr(f"{stem}.dist-info/METADATA", raw)
        self.expected[self.output / project / path.name] = path.read_bytes()

    def stage(self, version="0.7.0-beta.1", valid=False):
        run = subprocess.run([sys.executable, "-I", SCRIPT, version, self.source, self.output],
                             capture_output=True, text=True)
        if valid:
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual({p: p.read_bytes() for p in self.output.glob("*/*")}, self.expected)
        else:
            self.assertNotEqual(run.returncode, 0)
            self.assertFalse(self.output.exists())

    def test_release_and_prerelease_bytes(self):
        for tag, py in (("", ""), ("-alpha.0", "a0"), ("-beta.1", "b1"), ("-rc.12", "rc12")):
            with self.subTest(tag=tag):
                self.fixture("0.7.0" + py)
                self.stage("0.7.0" + tag, valid=True)

    def test_rejects_bytecode_before_staging(self):
        self.fixture()
        wheel = next((self.source / "python-x86_64-pc-windows-msvc").iterdir())
        with zipfile.ZipFile(wheel, "a") as archive:
            archive.writestr("tokenfold/__pycache__/types.cpython-312.pyc", b"cache")
        self.stage()

        self.fixture()
        source = next((self.source / "python-sdist").iterdir())
        with tarfile.open(source, "w:gz") as archive:
            raw = b"Name: tokenfold\nVersion: 0.7.0b1\n"
            info = tarfile.TarInfo("tokenfold-0.7.0b1/PKG-INFO")
            info.size = len(raw)
            archive.addfile(info, io.BytesIO(raw))
            archive.addfile(tarfile.TarInfo("tokenfold-0.7.0b1/types.pyo"))
        self.stage()

    def test_bad_versions_and_cross_target_names(self):
        self.fixture()
        for version in ("0.7.0", "0.7.0-beta.01", "0.7.0b1", "../0.7.0-beta.1"):
            self.stage(version)
        wheel = next((self.source / "python-aarch64-unknown-linux-gnu").iterdir())
        for bad in ("cp312-abi3-manylinux2014_aarch64", "cp311-cp311-manylinux2014_aarch64",
                    "cp311-abi3-linux_aarch64", "cp311-abi3-manylinux2014_aarch64.win_amd64",
                    "cp311-abi3-win_amd64"):
            changed = wheel.rename(wheel.with_name(f"tokenfold-0.7.0b1-{bad}.whl"))
            self.stage()
            changed.rename(wheel)

    def test_missing_extra_and_collision(self):
        self.fixture()
        runtime = self.source / "python-runtime"
        extra = runtime / "unrelated.whl"
        extra.write_bytes(b"extra")
        self.stage()
        extra.unlink()
        sdist = next(runtime.glob("*.tar.gz"))
        sdist.unlink()
        self.stage()
        other = next((self.source / "python-sdist").iterdir())
        sdist.with_name(other.name).write_bytes(other.read_bytes())
        self.stage()
        self.fixture()
        (self.source / "python-unexpected").mkdir()
        self.stage()

    def test_link_to_correct_artifact_is_rejected(self):
        self.fixture()
        target = next((self.source / "python-runtime").glob("*.whl"))
        wheel = target.rename(self.source.parent / target.name)
        try:
            target.symlink_to(wheel)
        except OSError:
            self.skipTest("symlink creation unavailable")
        self.stage()

    def test_metadata_cannot_redirect_publication(self):
        for suffix in (".tar.gz", "-py3-none-any.whl"):
            self.fixture()
            self.package("runtime", "0.7.0b1", suffix, identity="not-tokenfold")
            self.stage()


if __name__ == "__main__":
    unittest.main()
