"""Create a container build context from one verified release-job artifact."""
import hashlib
import importlib.util
from pathlib import Path
import shutil
import sys
import tarfile

spec = importlib.util.spec_from_file_location('release_assets', Path(__file__).with_name('stage-release-assets.py'))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


def verified_archive(artifact: Path, target: str) -> tuple[Path, str, dict[str, str]]:
    if target not in release.PLATFORMS:
        raise ValueError('unsupported release target')
    if not artifact.is_dir() or artifact.is_symlink():
        raise ValueError('invalid artifact directory')
    extension = '.exe' if target.endswith('-windows-msvc') else ''
    stem = f'tokenfold-{target}'
    cli = stem + extension
    archive = f'{stem}.tar.gz'
    proxy_sha = f'tokenfold-proxy-{target}{extension}.sha256'
    expected = {cli, f'{cli}.sha256', archive, f'{archive}.sha256', proxy_sha}
    if {p.name for p in artifact.iterdir()} != expected:
        raise ValueError('unexpected artifact contents')
    if any(p.is_symlink() or not p.is_file() for p in artifact.iterdir()):
        raise ValueError('artifact entries must be regular files')
    cli_digest = release.read_sha256_sidecar(artifact / f'{cli}.sha256', cli)
    archive_digest = release.read_sha256_sidecar(artifact / f'{archive}.sha256', archive)
    proxy_digest = release.read_sha256_sidecar(artifact / proxy_sha, 'tokenfold-proxy' + extension)
    for name, expected_digest in [(cli, cli_digest), (archive, archive_digest)]:
        with (artifact / name).open('rb') as source:
            if hashlib.file_digest(source, 'sha256').hexdigest() != expected_digest:
                raise ValueError(f'checksum mismatch: {name}')
    path = artifact / archive
    release.verify_cli_archive(path, extension, cli_digest, proxy_digest)
    return path, archive_digest, {'tokenfold' + extension: cli_digest, 'tokenfold-proxy' + extension: proxy_digest}


def prepare(artifact: Path, target: str, out: Path) -> None:
    if target not in {'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-musl'}:
        raise ValueError('unsupported image target')
    archive, archive_digest, binaries = verified_archive(artifact, target)
    out.mkdir()  # Never reuse a partial or pre-existing context.
    with tarfile.open(archive, 'r:gz') as tar:
        for name in binaries:
            with tar.extractfile(name) as source, (out / name).open('xb') as dest:
                shutil.copyfileobj(source, dest)
            (out / name).chmod(0o755)
    (out / 'data').mkdir()
    (out / 'data/.keep').touch()
    print(f'{target}: verified archive {archive_digest} and both executable digests')


if __name__ == '__main__':
    if len(sys.argv) != 4:
        sys.exit('usage: prepare-container-context.py ARTIFACT TARGET NEW_CONTEXT')
    prepare(Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3]))
