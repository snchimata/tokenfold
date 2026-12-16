"""Install and execute a verified same-run native pair without a registry or release."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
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


def stage_previous(install, extension, version, previous):
    tag, source, expected = previous
    match = re.fullmatch(r"v([0-9]{1,9})\.([0-9]{1,9})\.([0-9]{1,9})", tag)
    candidate = tuple(map(int, version.split("-", 1)[0].split(".")))
    if not match or tuple(map(int, match.groups())) >= candidate:
        raise ValueError("previous must be an older stable release tag")
    if (not re.fullmatch(r"[0-9a-fA-F]{64}", expected) or source.is_symlink()
            or not source.is_file() or sha256(source) != expected.lower()):
        raise ValueError("previous CLI must match its independently verified SHA-256")
    folder = install / tag
    folder.mkdir(parents=True)
    binary = folder / ("tokenfold" + extension)
    shutil.copy2(source, binary)
    if sha256(binary) != expected.lower():
        raise ValueError("previous CLI changed during staging")
    if not extension:
        binary.chmod(0o755)
    return binary


def file_state(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"expected a regular file: {path.name}")
    return sha256(path), path.stat().st_mtime_ns


def check_version(path, version, cwd, env):
    actual = subprocess.check_output([str(path), "--version"], cwd=cwd, env=env,
                                     timeout=10, text=True).strip()
    if actual != f"{path.stem} {version}":
        raise ValueError(f"incorrect installed {path.name} version")


def verify_folded_upgrade(cli, old_cli, root, env):
    source = (ROOT / "examples" / "toon_metrics.json").read_bytes()
    expected = json.loads(source, object_pairs_hook=tuple)
    for writer, flags in ((old_cli, []), (cli, ["--representation", "folded"])):
        folded = subprocess.run([writer, "compress", "--format", "json", *flags],
                                input=source, cwd=root, env=env, capture_output=True,
                                timeout=30, check=True).stdout
        if len(json.loads(folded)["__tf_rows__"]) != 120:
            raise ValueError("expected 120 folded rows")
        for reader in (cli, old_cli):
            decoded = subprocess.run([reader, "decode", "-"], input=folded, cwd=root, env=env,
                                     capture_output=True, timeout=30, check=True).stdout
            if json.loads(decoded, object_pairs_hook=tuple) != expected:
                raise ValueError("native upgrade or rollback changed ordered JSON")
    print("Verified 120 folded rows from both native writers with both readers")


def verify_retrieval(cli, old_cli, root, env, store, original):
    def check(data):
        reference = hashlib.sha256(data).hexdigest()
        for executable in (cli, old_cli):
            for namespace, expected in (("example", (0, data)), ("foreign", (8, b""))):
                recovered = subprocess.run([executable, "retrieve", reference, *store, namespace],
                                           cwd=root, env=env, capture_output=True, timeout=15)
                if (recovered.returncode, recovered.stdout) != expected:
                    raise ValueError(f"{executable.parent.name}: retrieval failed for {namespace}")

    check(original)
    rows = [{"id": i, "detail": "reversible evidence is kept outside this payload " * 12}
            for i in range(20)]
    result = subprocess.run([cli, "compress", "--fidelity", "reversible", "--keep-ratio", "0.4",
                             "--target-tokens", "1500", "--require-target", *store, "example"],
                            input=json.dumps({"rows": rows}, separators=(",", ":")).encode(),
                            cwd=root, env=env, capture_output=True, timeout=30, check=True)
    markers = 0
    for actual, row in zip(json.loads(result.stdout)["rows"], rows, strict=True):
        if actual == row:
            continue
        data = json.dumps(row, separators=(",", ":")).encode()
        marker = actual["$tf_ref"]
        if marker["hash"] != hashlib.sha256(data).hexdigest() or marker["namespace"] != "example":
            raise ValueError("invalid candidate retrieval marker")
        check(data)
        markers += 1
    if not markers:
        raise ValueError("candidate did not write any reversible rows")
    print(f"Verified {markers} candidate rows with both CLIs and namespace isolation")


def rehearsal(artifact, target, previous=None):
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
        checksums = remote / "SHA256SUMS"
        checksums.write_text(f"{digest}  {archive.name}\n", encoding="ascii")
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
            "TOKENFOLD_CONFIG_DIR": str(root / "config"),
        })
        installed = install / tag
        prior = {}
        if previous:
            old_cli = stage_previous(install, ".exe" if os_name == "Windows" else "", version, previous)
            check_version(old_cli, previous[0][1:], root, env)
            original = json.dumps([{"path": f"sample/line-{i}", "event": "received", "number": i}
                                   for i in range(100)], separators=(",", ":")).encode()
            store = ["--retrieval-store", str(root / "store"), "--retrieval-namespace"]
            subprocess.run([old_cli, "compress", "--format", "json", "--prune", "--keep-ratio", "0.3",
                            *store, "example"], input=original, cwd=root, env=env,
                           capture_output=True, timeout=30, check=True)
            state = Path(env["TOKENFOLD_DATA_DIR"]) / "upgrade-canary"
            state.parent.mkdir(exist_ok=True)
            state.write_bytes(b"private installation rehearsal state\n")
            prior = {path: file_state(path) for path in (old_cli, state)}
            checksums.write_text(f"{'0' * 64}  {archive.name}\n", encoding="ascii")
            refusal = subprocess.run(command, cwd=root, env=env, timeout=60,
                                     capture_output=True, text=True)
            if (refusal.returncode == 0 or "sha-256 verification failed" not in refusal.stderr.lower()
                    or {p.name for p in install.iterdir()} != {previous[0]}
                    or any(file_state(path) != original for path, original in prior.items())):
                raise ValueError("bad archive checksum did not safely refuse the upgrade")
            checksums.write_text(f"{digest}  {archive.name}\n", encoding="ascii")
        subprocess.run(command, cwd=root, env=env, timeout=60, check=True)
        if any(file_state(path) != original for path, original in prior.items()):
            raise ValueError("upgrade changed the prior release or private state")
        if {item.name for item in installed.iterdir()} != binaries.keys():
            raise ValueError("unexpected installed payload")
        before = {}
        for name, expected in binaries.items():
            path = installed / name
            if path.is_symlink() or not path.is_file() or sha256(path) != expected:
                raise ValueError(f"installed {name} does not match the verified artifact")
            before[path] = path.stat().st_mtime_ns
            check_version(path, version, root, env)
        cli = next(path for path in before if path.stem == "tokenfold")
        result = subprocess.run([str(cli), "compress", "--format", "json"], cwd=root, env=env,
                                input=b'{ "ready" : true }\n', capture_output=True, timeout=10, check=True)
        if result.stdout.rstrip(b"\r\n") != b'{"ready":true}':
            raise ValueError("installed CLI compression did not return the expected JSON")
        subprocess.run(command, cwd=root, env=env, timeout=60, check=True)
        if any(path.stat().st_mtime_ns != modified or sha256(path) != binaries[path.name]
               for path, modified in before.items()):
            raise ValueError("reinstall changed a verified binary")
        if previous:
            if ({p.name for p in install.iterdir()} != {previous[0], tag}
                    or any(file_state(path) != original for path, original in prior.items())):
                raise ValueError("upgrade changed the prior release or private state")
            check_version(old_cli, previous[0][1:], root, env)
            verify_folded_upgrade(cli, old_cli, root, env)
            verify_retrieval(cli, old_cli, root, env, store, original)
            print(f"{target}: verified namespace isolation and exact retrieval after upgrade and rollback")
            print(f"{target}: {previous[0]} CLI and private state preserved on bad checksum, upgrade and reinstall")
    print(f"{target}: installed and executed both {tag} binaries; byte-identical reinstall ({digest})")
    print("Download/attestation commands were stubbed; this is not a registry or provenance qualification.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifact", type=Path)
    parser.add_argument("target")
    parser.add_argument("--previous", nargs=3, metavar=("STABLE_TAG", "CLI", "SHA256"),
                        help="seed a verified older native release CLI and test upgrade preservation")
    args = parser.parse_args()
    previous = None
    if args.previous:
        tag, binary, digest = args.previous
        previous = tag, Path(binary).absolute(), digest
    rehearsal(args.artifact.absolute(), args.target, previous)
