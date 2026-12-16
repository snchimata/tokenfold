"""Pin, validate, and stage the npm addons from the original release run."""
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import tarfile


PLATFORMS = {
    "sdk-native-aarch64-apple-darwin": "darwin-arm64",
    "sdk-native-x86_64-apple-darwin": "darwin-x64",
    "sdk-native-aarch64-unknown-linux-gnu": "linux-arm64",
    "sdk-native-x86_64-unknown-linux-gnu": "linux-x64",
    "sdk-native-aarch64-unknown-linux-musl": "linux-arm64-musl",
    "sdk-native-x86_64-unknown-linux-musl": "linux-x64-musl",
    "sdk-native-x86_64-pc-windows-msvc": "win32-x64",
}


def read_json(path: str):
    return json.loads(Path(path).read_bytes())


def artifact_list(path: str):
    return [item for page in read_json(path) for item in page["artifacts"]]


def validate_artifacts(artifacts: list[dict]) -> str:
    names = [item["name"] for item in artifacts]
    if len(set(names)) != len(names):
        raise ValueError("duplicate native addon artifact names")
    if set(names) != set(PLATFORMS):
        raise ValueError("missing or unexpected native addon artifact names")
    ids = [item["id"] for item in artifacts]
    if any(type(value) is not int or value < 1 for value in ids) or len(set(ids)) != len(ids):
        raise ValueError("expected unique artifact IDs")
    now = datetime.now(timezone.utc)
    for item in artifacts:
        if item["expired"] is not False or datetime.fromisoformat(item["expires_at"]) <= now:
            raise ValueError(f"native addon artifact expired: {item['name']}")
    return ",".join(map(str, sorted(ids)))


def pin(run_id: str, artifacts_path: str) -> str:
    if not re.fullmatch(r"[1-9][0-9]*", run_id):
        raise ValueError("invalid release run ID")
    ids = validate_artifacts([item for item in artifact_list(artifacts_path) if item["name"] in PLATFORMS])
    return f"{run_id}:{ids}"


def select(receipt: str, repo: str, version: str, sha: str, run_path: str, artifacts_path: str) -> str:
    if not re.fullmatch(r"[1-9][0-9]*:[1-9][0-9]*(?:,[1-9][0-9]*)*", receipt):
        raise ValueError("expected native addon receipt RUN_ID:ID[,ID...]")
    run_id, id_list = receipt.split(":")
    ids = list(map(int, id_list.split(",")))
    if len(ids) != len(PLATFORMS):
        raise ValueError(f"expected {len(PLATFORMS)} native addon artifact IDs")
    pinned = set(ids)
    if len(pinned) != len(PLATFORMS):
        raise ValueError("expected unique artifact IDs")

    run = read_json(run_path)
    tag = f"v{version}"
    workflow = ".github/workflows/release.yml"
    if (run["id"] != int(run_id) or run["event"] != "push" or run["head_sha"] != sha
            or run["status"] != "completed" or run["conclusion"] != "success"
            or run["head_branch"] not in (tag, f"refs/tags/{tag}")
            or run["path"] not in (workflow, f"{workflow}@refs/tags/{tag}")
            or run["repository"]["full_name"] != repo or run["head_repository"]["full_name"] != repo):
        raise ValueError(f"release run {run_id} is not the successful {workflow} run for {repo} {tag} at {sha}")
    selected = [item for item in artifact_list(artifacts_path) if item["id"] in pinned]
    if {item["id"] for item in selected} != pinned:
        raise ValueError("pinned artifact ID missing from the release run; refusing replacements")
    return validate_artifacts(selected)


def verify_package(path: Path, platform: str, version: str) -> None:
    host, cpu, *libc = platform.split("-")
    expected = {"name": f"@tokenfold/native-{platform}", "version": version, "main": "tokenfold.node",
                "os": [host], "cpu": [cpu], "libc": (libc or ["glibc"]) if host == "linux" else None}
    manifest = "package/package.json"
    missing = {manifest, "package/LICENSE", "package/tokenfold.node"}
    error = f"invalid npm package metadata or members in {path.name}"
    package = None
    try:
        with tarfile.open(path, "r|gz") as archive:
            for member in archive:
                if member.name not in missing or not member.isfile() or member.size <= 0:
                    raise ValueError(error)
                missing.remove(member.name)
                if member.name == manifest:
                    if member.size > 64 * 1024:
                        raise ValueError(error)
                    with archive.extractfile(member) as source:
                        package = json.load(source)
    except (tarfile.TarError, OSError, EOFError, UnicodeError, json.JSONDecodeError) as exc:
        raise ValueError(error) from exc
    if missing or not isinstance(package, dict) or any(package.get(key) != value for key, value in expected.items()):
        raise ValueError(error)


def stage(version: str, source_dir: str, output_dir: str) -> None:
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?(?:\+[A-Za-z0-9.-]+)?", version):
        raise ValueError("invalid npm addon version")
    source, output = Path(source_dir), Path(output_dir)
    if {folder.name for folder in source.iterdir()} != set(PLATFORMS):
        raise ValueError("missing or unexpected downloaded addon artifact directories")
    tarballs = []
    for name, platform in PLATFORMS.items():
        folder = source / name
        tarball = folder / f"tokenfold-native-{platform}-{version}.tgz"
        sidecar = folder / (tarball.name + ".sha256")
        if (folder.is_symlink() or not folder.is_dir() or set(folder.iterdir()) != {tarball, sidecar}
                or any(path.is_symlink() or not path.is_file() or path.stat().st_size == 0 for path in (tarball, sidecar))):
            raise ValueError(f"missing or unexpected files in {name}")
        fields = sidecar.read_text(encoding="ascii").split()
        if len(fields) != 2 or not re.fullmatch(r"[0-9a-f]{64}", fields[0]) or fields[1] != tarball.name:
            raise ValueError(f"invalid SHA-256 sidecar for {tarball.name}")
        with tarball.open("rb") as data:
            if hashlib.file_digest(data, "sha256").hexdigest() != fields[0]:
                raise ValueError(f"checksum mismatch for {tarball.name}")
        verify_package(tarball, platform, version)
        tarballs.append(tarball)

    output.mkdir(parents=True)
    for tarball in tarballs:
        shutil.copyfile(tarball, output / tarball.name)


if __name__ == "__main__":
    actions = {"pin": (pin, 2), "select": (select, 6), "stage": (stage, 3)}
    if len(sys.argv) < 2 or sys.argv[1] not in actions:
        sys.exit("usage: native-addon-handoff.py {pin|select|stage} ARGS...")
    function, count = actions[sys.argv[1]]
    if len(sys.argv[2:]) != count:
        sys.exit(f"expected {count} arguments for {sys.argv[1]}")
    try:
        result = function(*sys.argv[2:])
    except (OSError, KeyError, TypeError, ValueError) as error:
        sys.exit(str(error))
    if result is not None:
        print(result)
