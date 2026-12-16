"""Validate the public asset inventory before giving files to GitHub Releases."""
import gzip
import hashlib
from pathlib import Path
import re
import shutil
import sys
import tarfile
import zlib

from release_sboms import MAX_DOCUMENT_BYTES, decode_inventory, decode_json, third_party_licenses


# Keep in sync with the CLI release matrix. Both GNU and musl npm addons stay
# in the workflow handoff, not on the public download page.
PLATFORMS = {
    "x86_64-apple-darwin": "darwin-x64",
    "aarch64-apple-darwin": "darwin-arm64",
    "x86_64-unknown-linux-musl": "linux-x64",
    "aarch64-unknown-linux-musl": "linux-arm64",
    "x86_64-pc-windows-msvc": "win32-x64",
}


def read_sha256_sidecar(path: Path, name: str) -> str:
    # GNU sha256sum prefixes the filename with '*' in binary mode (Git Bash on Windows).
    match = re.fullmatch(r"([0-9a-f]{64}) [ *]" + re.escape(name) + r"(?:\r?\n)?",
                         path.read_bytes().decode("ascii"))
    if match is None:
        raise ValueError(f"invalid SHA-256 sidecar for {name}")
    return match[1]


def verify_cli_archive(path: Path, extension: str, standalone_digest: str, proxy_digest: str) -> None:
    cli = "tokenfold" + extension
    digests = {cli: standalone_digest, "tokenfold-proxy" + extension: proxy_digest}
    missing = set(digests)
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
                with archive.extractfile(member) as binary:
                    if hashlib.file_digest(binary, "sha256").hexdigest() != digests[member.name]:
                        label = "CLI" if member.name == cli else "proxy"
                        raise ValueError(f"archived {label} does not match the build in {path.name}")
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
                not item.isfile() or item.size > MAX_DOCUMENT_BYTES for item in members
            ):
                raise ValueError("unexpected SBOM bundle members")
            with archive.extractfile("index.json") as entry:
                index = decode_json(entry.read(), "SBOM index")
            if index["version"] != version:
                raise ValueError(f"SBOM bundle version does not match {version}")
            entries = index["inventories"]
            if sorted(entry["file"] for entry in entries) != sorted(expected):
                raise ValueError("unexpected SBOM bundle index entries")
            documents = {}
            for entry in entries:
                name = entry["file"]
                if (entry["binary"], entry["target"]) != expected[name]:
                    raise ValueError(f"incorrect SBOM bundle index identity for {name}")
                with archive.extractfile(name) as source:
                    raw = source.read()
                    if hashlib.sha256(raw).hexdigest() != entry["sha256"]:
                        raise ValueError(f"SBOM checksum mismatch for {name}")
                documents[name] = decode_inventory(raw, *expected[name], version, name)
            if index.get("third_party_licenses") != third_party_licenses(documents):
                raise ValueError("license report does not match the bundled SBOMs")
    except (tarfile.TarError, EOFError, AttributeError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f"invalid SBOM bundle: {error}") from error


def verify_zsync(image: Path, sidecar: Path) -> None:
    with sidecar.open("rb") as source:
        header, separator, _ = source.read(8192).partition(b"\n\n")
    if not separator or not header.startswith(b"zsync: "):
        raise ValueError(f"invalid zsync header for {image.name}")

    fields = {}
    for line in header.split(b"\n")[1:]:
        key, colon, value = line.partition(b":")
        key = key.strip()
        if not colon or not key or key in fields:
            raise ValueError(f"invalid or duplicate zsync field for {image.name}")
        fields[key] = value.strip()

    length = image.stat().st_size
    block_size = fields.get(b"Blocksize", b"")
    widths = re.fullmatch(rb"[12],([1-4]),([1-9]|1[0-6])", fields.get(b"Hash-Lengths", b""))
    if not re.fullmatch(rb"[1-9][0-9]{0,9}", block_size) or not widths:
        raise ValueError(f"invalid zsync block parameters for {image.name}")
    size = int(block_size)
    if size & (size - 1):
        raise ValueError(f"invalid zsync block size for {image.name}")
    blocks = (length + size - 1) // size
    table_size = blocks * (int(widths[1]) + int(widths[2]))
    if sidecar.stat().st_size != len(header) + len(separator) + table_size:
        raise ValueError(f"zsync block table length does not match {image.name}")

    # SHA-1 is the zsync format's consistency check; release integrity uses SHA-256.
    with image.open("rb") as source:
        sha1 = hashlib.file_digest(source, lambda: hashlib.sha1(usedforsecurity=False)).hexdigest()
    for key, expected in (
        ("Filename", image.name),
        ("URL", image.name),
        ("Length", str(length)),
        ("SHA-1", sha1),
    ):
        if fields.get(key.encode()) != expected.encode():
            raise ValueError(f"zsync {key} does not match {image.name}")


def stage(version: str, dist: Path, output: Path) -> None:
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?(?:\+[A-Za-z0-9.-]+)?", version):
        raise ValueError(f"invalid release version: {version}")
    assets = {}
    checksummed = set()
    private = set()
    cli_archives = []
    appimages = []

    def add(folder: str, name: str, *, checksum: bool = False) -> None:
        if name in assets:
            raise ValueError(f"duplicate release asset basename: {name}")
        assets[name] = dist / folder / name
        if checksum:
            checksummed.add(name)
            add(folder, name + ".sha256")
            private.add(name + ".sha256")

    for target, platform in PLATFORMS.items():
        cli = f"tokenfold-{target}"
        extension = ".exe" if platform == "win32-x64" else ""
        add(cli, cli + extension, checksum=True)
        add(cli, cli + ".tar.gz", checksum=True)
        proxy_checksum = f"tokenfold-proxy-{target}{extension}.sha256"
        add(cli, proxy_checksum)
        private.update((cli + extension, proxy_checksum))
        cli_archives.append((cli + extension, cli + ".tar.gz", extension, proxy_checksum))
        addon = f"sdk-native-{target.replace('-musl', '-gnu')}"
        name = f"tokenfold-native-{platform}-{version}.tgz"
        add(addon, name, checksum=True)
        private.add(name)
        if target.endswith("-musl"):
            name = f"tokenfold-native-{platform}-musl-{version}.tgz"
            add(f"sdk-native-{target}", name, checksum=True)
            private.add(name)

    for arch in ("x86_64", "aarch64"):
        image = f"tokenfold-{version}-anylinux-{arch}.AppImage"
        add(f"tokenfold-anylinux-{arch}", image, checksum=True)
        add(f"tokenfold-anylinux-{arch}", image + ".zsync", checksum=True)
        appimages.append(image)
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
        digest = read_sha256_sidecar(assets[name + ".sha256"], name)
        with assets[name].open("rb") as asset:
            if hashlib.file_digest(asset, "sha256").hexdigest() != digest:
                raise ValueError(f"checksum mismatch for {name}")
        digests[name] = digest
    for cli, archive, extension, proxy_checksum in cli_archives:
        proxy_digest = read_sha256_sidecar(assets[proxy_checksum], "tokenfold-proxy" + extension)
        verify_cli_archive(assets[archive], extension, digests[cli], proxy_digest)
    for image in appimages:
        verify_zsync(assets[image], assets[image + ".zsync"])
    verify_sboms(assets["tokenfold-sboms.tar.gz"], version)

    output.mkdir()  # A retry must not reuse a partially staged directory.
    public = assets.keys() - private
    checksums = []
    for name in sorted(public):
        shutil.copyfile(assets[name], output / name)
        digest = digests.get(name)
        if digest is None:
            with assets[name].open("rb") as asset:
                digest = hashlib.file_digest(asset, "sha256").hexdigest()
        checksums.append(f"{digest}  {name}\n")
    (output / "SHA256SUMS").write_text("".join(checksums), encoding="ascii", newline="\n")
    print(f"Staged {len(public) + 1} validated public assets")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: stage-release-assets.py VERSION ARTIFACT_DIR OUTPUT_DIR")
    try:
        stage(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (OSError, ValueError) as error:
        sys.exit(str(error))
