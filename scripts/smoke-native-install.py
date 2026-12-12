"""Install and execute a verified same-run native pair without a registry or release."""
import hashlib
import importlib.util
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import tomllib

from test_native_installers import BASH_RUNNER, POWERSHELL, POWERSHELL_RUNNER, ROOT

spec = importlib.util.spec_from_file_location(
    "release_artifact", Path(__file__).with_name("prepare-container-context.py"))
release_artifact = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release_artifact)


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def rehearsal(artifact, target):
    os_name, machine = platform.system(), platform.machine().lower()
    native = {
        ("Linux", "x86_64"): "x86_64-unknown-linux-musl",
        ("Linux", "aarch64"): "aarch64-unknown-linux-musl",
        ("Darwin", "x86_64"): "x86_64-apple-darwin",
        ("Darwin", "arm64"): "aarch64-apple-darwin",
        ("Windows", "amd64"): "x86_64-pc-windows-msvc",
    }.get((os_name, machine))
    if target != native:
        raise ValueError("installer rehearsal must run on the native release target")
    archive, digest, binaries = release_artifact.verified_archive(artifact, target)
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    tag = "v" + version

    with tempfile.TemporaryDirectory(prefix="tokenfold-native-install-") as temporary:
        root = Path(temporary).resolve()
        install, remote = root / "install path", root / "remote"
        remote.mkdir()
        # Keep the fixture separate from the verified same-run artifact.
        shutil.copyfile(archive, remote / archive.name)
        (remote / "SHA256SUMS").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
        extension = "ps1" if os_name == "Windows" else "sh"
        runner = root / f"probe.{extension}"
        if extension == "ps1":
            if not POWERSHELL:
                raise ValueError("Windows installer requires PowerShell")
            runner.write_text(POWERSHELL_RUNNER, encoding="ascii")
            command = [POWERSHELL, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
                       "-File", str(runner)]
        else:
            runner.write_text(BASH_RUNNER, encoding="ascii", newline="\n")
            command = ["bash", str(runner)]
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
        env.update({
            "FIXTURE_REMOTE": remote.as_posix(), "FIXTURE_ARCHIVE": archive.name,
            "FIXTURE_TARGET": install.as_posix(), "FIXTURE_TAG": tag, "FIXTURE_INPUT_TAG": tag,
            "FIXTURE_ARCH": machine, "FIXTURE_SYSTEM": os_name, "FIXTURE_ATTEST_RESULT": "0",
            "FIXTURE_CURL_VERSION": "8.4.0", "FIXTURE_PUBLISH_RACE": "0",
            "FIXTURE_BASE": f"https://github.com/snchimata/tokenfold/releases/download/{tag}/",
            "FIXTURE_INSTALLER": (ROOT / f"install.{extension}").as_posix(),
            "TOKENFOLD_ANALYTICS_ENABLED": "false", "TOKENFOLD_DATA_DIR": str(root / "appdata"),
        })
        subprocess.run(command, cwd=root, env=env, timeout=60, check=True)
        installed = install / tag
        if {item.name for item in installed.iterdir()} != binaries.keys():
            raise ValueError("unexpected installed payload")
        before = {}
        for name, expected in binaries.items():
            path = installed / name
            if path.is_symlink() or not path.is_file() or sha256(path) != expected:
                raise ValueError(f"installed {name} does not match the verified artifact")
            before[path] = path.stat().st_mtime_ns
            actual = subprocess.check_output([str(path), "--version"], cwd=root, env=env,
                                             timeout=10, text=True).strip()
            if actual != f"{path.stem} {version}":
                raise ValueError(f"incorrect installed {name} version")
        cli = next(path for path in before if path.stem == "tokenfold")
        result = subprocess.run([str(cli), "compress", "--format", "json"], cwd=root, env=env,
                                input=b'{ "ready" : true }\n', capture_output=True, timeout=10, check=True)
        if result.stdout.rstrip(b"\r\n") != b'{"ready":true}':
            raise ValueError("installed CLI compression did not return the expected JSON")
        subprocess.run(command, cwd=root, env=env, timeout=60, check=True)
        if any(path.stat().st_mtime_ns != modified or sha256(path) != binaries[path.name]
               for path, modified in before.items()):
            raise ValueError("reinstall changed a verified binary")
    print(f"{target}: installed and executed both {tag} binaries; byte-identical reinstall ({digest})")
    print("Download/attestation commands were stubbed; this is not a registry or provenance qualification.")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: smoke-native-install.py ARTIFACT TARGET")
    rehearsal(Path(sys.argv[1]).absolute(), sys.argv[2])
