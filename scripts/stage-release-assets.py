"""Validate the public asset inventory before giving files to GitHub Releases."""
import gzip
import hashlib
import json
from pathlib import Path
import re
import shutil
import sys
import tarfile
import zlib


# Keep in sync with the release and SDK build matrices. CLI Linux uses musl;
# the Node addons use GNU (manylinux), but share the platform package names.
PLATFORMS = {
    "x86_64-apple-darwin": "darwin-x64",
    "aarch64-apple-darwin": "darwin-arm64",
    "x86_64-unknown-linux-musl": "linux-x64",
    "aarch64-unknown-linux-musl": "linux-arm64",
    "x86_64-pc-windows-msvc": "win32-x64",
}


def verify_cli_archive(path: Path, extension: str, standalone_digest: str) -> None:
    cli = "tokenfold" + extension
    missing = {cli, "tokenfold-proxy" + extension}
    try:
        with gzip.open(path, "rb") as stream, tarfile.open(fileobj=stream, mode="r|") as archive:
            for member in archive:
                if member.name not in missing:
                    raise ValueError(f"unexpected archive member in {path.name}: {member.name}")
                if member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE) or member.size <= 0:
                    raise ValueError(f"invalid executable file in {path.name}: {member.name}")
                if not extension and not member.mode & 0o100:
                    raise ValueError(f"archive member not executable in {path.name}: {member.name}")
                missing.remove(member.name)
                if member.name == cli:
                    with archive.extractfile(member) as binary:
                        if hashlib.file_digest(binary, "sha256").hexdigest() != standalone_digest:
                            raise ValueError(f"archived CLI does not match the standalone CLI in {path.name}")
            # Tar iteration can stop before gzip has checked its integrity trailer.
            while stream.read(64 * 1024):
                pass
    except (gzip.BadGzipFile, tarfile.TarError, EOFError, zlib.error) as error:
        raise ValueError(f"invalid binary archive {path.name}: {error}") from error
    if missing:
        raise ValueError(f"missing executable in {path.name}: {min(missing)}")


def verify_sboms(path: Path, version: str) -> None:
    expected = {f"{binary}-{target}.cdx.json": (binary, target)
                for target in PLATFORMS for binary in ("tokenfold", "tokenfold-proxy")}
    try:
        with tarfile.open(path, "r:gz") as archive:
            members = archive.getmembers()
            if sorted(item.name for item in members) != sorted(["index.json", *expected]) or any(
                not item.isfile() for item in members
            ):
                raise ValueError("unexpected SBOM bundle members")
            with archive.extractfile("index.json") as entry:
                index = json.load(entry)
            if index["version"] != version:
                raise ValueError(f"SBOM bundle version does not match {version}")
            entries = index["inventories"]
            if sorted(entry["file"] for entry in entries) != sorted(expected):
                raise ValueError("unexpected SBOM bundle index entries")
            for entry in entries:
                name = entry["file"]
                if (entry["binary"], entry["target"]) != expected[name]:
                    raise ValueError(f"incorrect SBOM bundle index identity for {name}")
                with archive.extractfile(name) as source:
                    if hashlib.file_digest(source, "sha256").hexdigest() != entry["sha256"]:
                        raise ValueError(f"SBOM checksum mismatch for {name}")
    except (tarfile.TarError, EOFError, KeyError, TypeError, json.JSONDecodeError) as error:
        raise ValueError(f"invalid SBOM bundle: {error}") from error


def stage(version: str, dist: Path, output: Path) -> None:
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?(?:\+[A-Za-z0-9.-]+)?", version):
        raise ValueError(f"invalid release version: {version}")
    assets = {}
    checksummed = set()
    cli_archives = []

    def add(folder: str, name: str, *, checksum: bool = False) -> None:
        if name in assets:
            raise ValueError(f"duplicate release asset basename: {name}")
        assets[name] = dist / folder / name
        if checksum:
            checksummed.add(name)
            add(folder, name + ".sha256")

    for target, platform in PLATFORMS.items():
        cli = f"tokenfold-{target}"
        extension = ".exe" if platform == "win32-x64" else ""
        add(cli, cli + extension, checksum=True)
        add(cli, cli + ".tar.gz", checksum=True)
        cli_archives.append((cli + extension, cli + ".tar.gz", extension))
        # Public fallback until publishing can retrieve the exact release-run artifacts.
        addon = f"sdk-native-{target.replace('-musl', '-gnu')}"
        add(addon, f"tokenfold-native-{platform}-{version}.tgz", checksum=True)

    for arch in ("x86_64", "aarch64"):
        image = f"tokenfold-{version}-anylinux-{arch}.AppImage"
        add(f"tokenfold-anylinux-{arch}", image, checksum=True)
        add(f"tokenfold-anylinux-{arch}", image + ".zsync")
    add("sbom", "tokenfold-sboms.tar.gz")

    folders = {path.parent for path in assets.values()}
    actual_folders = set(dist.iterdir())
    if extra := actual_folders - folders:
        raise ValueError(f"unexpected artifact: {min(extra)}")
    if missing := folders - actual_folders:
        raise ValueError(f"missing artifact: {min(missing)}")
    for folder in sorted(folders):
        if folder.is_symlink() or not folder.is_dir():
            raise ValueError(f"unexpected artifact layout: {folder}")
    expected = set(assets.values())
    actual = {path for folder in folders for path in folder.iterdir()}
    if extra := actual - expected:
        raise ValueError(f"unexpected release asset: {min(extra)}")
    if missing := expected - actual:
        raise ValueError(f"missing release asset: {min(missing)}")
    for path in sorted(actual):
        if path.is_symlink() or not path.is_file() or path.stat().st_size == 0:
            raise ValueError(f"unexpected non-file or empty release asset: {path}")

    digests = {}
    for name in sorted(checksummed):
        # GNU sha256sum prefixes the filename with '*' in binary mode (Git Bash on Windows).
        sidecar = assets[name + ".sha256"].read_bytes().decode("ascii")
        match = re.fullmatch(r"([0-9a-f]{64}) [ *]" + re.escape(name) + r"(?:\r?\n)?", sidecar)
        if match is None:
            raise ValueError(f"invalid SHA-256 sidecar for {name}")
        digest = match[1]
        with assets[name].open("rb") as asset:
            if hashlib.file_digest(asset, "sha256").hexdigest() != digest:
                raise ValueError(f"checksum mismatch for {name}")
        digests[name] = digest
    for cli, archive, extension in cli_archives:
        verify_cli_archive(assets[archive], extension, digests[cli])
    verify_sboms(assets["tokenfold-sboms.tar.gz"], version)

    output.mkdir()  # A retry must not reuse a partially staged directory.
    for name, path in sorted(assets.items()):
        shutil.copyfile(path, output / name)
    print(f"Staged {len(assets)} validated public assets")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: stage-release-assets.py VERSION ARTIFACT_DIR OUTPUT_DIR")
    try:
        stage(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (OSError, ValueError) as error:
        sys.exit(str(error))
