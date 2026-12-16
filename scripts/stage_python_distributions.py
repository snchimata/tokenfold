"""Check unmerged Python artifacts and stage the tested bytes by PyPI project."""
from email.parser import BytesHeaderParser
from pathlib import Path
import re
import shutil
import sys
import tarfile
import zipfile


def python_version(version):
    match = re.fullmatch(r"((?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2})(?:-(alpha|beta|rc)\.(0|[1-9][0-9]*))?", version)
    if not match:
        raise ValueError("expected release version without v prefix")
    base, phase, number = match.groups()
    return base if not phase else base + {"alpha": "a", "beta": "b", "rc": "rc"}[phase] + number


def wheel_tags():
    yield "x86_64-pc-windows-msvc", r"win_amd64"
    yield "x86_64-apple-darwin", r"macosx_(?:10_1[0-9]|(?:1[1-9]|[2-9][0-9])_0)_x86_64"
    yield "aarch64-apple-darwin", r"macosx_(?:1[1-9]|[2-9][0-9])_0_arm64"
    for arch in ("x86_64", "aarch64"):
        yield f"{arch}-unknown-linux-musl", f"musllinux_1_2_{arch}"
        modern, legacy = f"manylinux_2_17_{arch}", f"manylinux2014_{arch}"
        yield f"{arch}-unknown-linux-gnu", rf"(?:{modern}(?:\.{legacy})?|{legacy}(?:\.{modern})?)"


def reject_bytecode(name):
    # Compiled code can carry local paths and stale source across Python versions.
    if "__pycache__" in name.replace("\\", "/").split("/") or name.lower().endswith((".pyc", ".pyo")):
        raise ValueError("Python bytecode in distribution")


def verify_identity(path, project, version):
    # Inspect member names and root metadata without extracting or executing the package.
    stem = f"{project.replace('-', '_')}-{version}"
    if path.suffix == ".whl":
        with zipfile.ZipFile(path) as archive:
            for name in archive.namelist():
                reject_bytecode(name)
            expected = f"{stem}.dist-info/METADATA"
            entries = [item for item in archive.infolist() if item.filename.endswith(".dist-info/METADATA")]
            if len(entries) != 1 or entries[0].filename != expected or entries[0].file_size > 1_048_576:
                raise ValueError(f"invalid wheel metadata in {path.name}")
            raw = archive.read(entries[0])
    else:
        with tarfile.open(path, "r|gz") as archive:
            raw = None
            for item in archive:
                reject_bytecode(item.name)
                if item.name == f"{stem}/PKG-INFO":
                    if raw is not None or not item.isfile() or item.size > 1_048_576:
                        raise ValueError(f"invalid source metadata in {path.name}")
                    raw = archive.extractfile(item).read()
            if raw is None:
                raise ValueError(f"missing source metadata in {path.name}")
    metadata = BytesHeaderParser().parsebytes(raw)
    if metadata.get_all("Name") != [project] or metadata.get_all("Version") != [version]:
        raise ValueError(f"wrong project or version in {path.name}")


def stage(version, source, output):
    version = python_version(version)
    expected = {
        f"python-{target}": [rf"tokenfold-{re.escape(version)}-cp311-abi3-{tag}\.whl"]
        for target, tag in wheel_tags()
    }
    expected["python-sdist"] = [re.escape(f"tokenfold-{version}.tar.gz")]
    expected["python-runtime"] = [
        re.escape(f"tokenfold_select_runtime-{version}{suffix}")
        for suffix in (".tar.gz", "-py3-none-any.whl")
    ]
    if source.is_symlink() or {entry.name for entry in source.iterdir()} != expected.keys():
        raise ValueError("expected seven native wheel artifacts, one sdist and one runtime artifact")
    staged = {}
    for artifact, patterns in expected.items():
        folder = source / artifact
        if folder.is_symlink() or not folder.is_dir():
            raise ValueError(f"invalid artifact: {artifact}")
        files = list(folder.iterdir())
        if len(files) != len(patterns):
            raise ValueError(f"unexpected artifact contents: {artifact}")
        project = "tokenfold-select-runtime" if artifact == "python-runtime" else "tokenfold"
        for pattern in patterns:
            matches = [path for path in files if re.fullmatch(pattern, path.name)]
            if len(matches) != 1 or matches[0].name in staged:
                raise ValueError(f"missing, duplicate or invalid distribution in {artifact}")
            path = matches[0]
            if path.is_symlink() or not path.is_file():
                raise ValueError(f"invalid distribution: {path.name}")
            verify_identity(path, project, version)
            staged[path.name] = project, path
    output.mkdir(mode=0o700)
    for name, (project, path) in staged.items():
        (output / project).mkdir(mode=0o700, exist_ok=True)
        shutil.copyfile(path, output / project / name)


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: stage_python_distributions.py VERSION INPUT OUTPUT")
    try:
        stage(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
        sys.exit(str(error))
