import hashlib
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/prepare-container-context.py'
TARGET = 'x86_64-unknown-linux-musl'


class PrepareContextTest(unittest.TestCase):
    def test_verified_pair_and_tampered_archive(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            artifact = root / 'artifact'
            artifact.mkdir()
            binaries = {'tokenfold': b'cli fixture', 'tokenfold-proxy': b'proxy fixture'}
            standalone = artifact / f'tokenfold-{TARGET}'
            standalone.write_bytes(binaries['tokenfold'])
            archive = artifact / f'tokenfold-{TARGET}.tar.gz'
            with tarfile.open(archive, 'w:gz') as tar:
                for name, data in binaries.items():
                    member = tarfile.TarInfo(name)
                    member.mode = 0o755
                    member.size = len(data)
                    tar.addfile(member, io.BytesIO(data))
            for path, name in [(standalone, standalone.name), (archive, archive.name)]:
                (artifact / f'{name}.sha256').write_text(f'{hashlib.sha256(path.read_bytes()).hexdigest()}  {name}\n')
            (artifact / f'tokenfold-proxy-{TARGET}.sha256').write_text(
                f'{hashlib.sha256(binaries["tokenfold-proxy"]).hexdigest()}  tokenfold-proxy\n')
            run = lambda dst: subprocess.run([sys.executable, str(SCRIPT), str(artifact), TARGET, str(dst)], capture_output=True)
            out = root / 'out'
            self.assertEqual(run(out).returncode, 0)
            self.assertEqual((out / 'tokenfold').read_bytes(), binaries['tokenfold'])
            self.assertEqual((out / 'tokenfold-proxy').read_bytes(), binaries['tokenfold-proxy'])
            self.assertTrue((out / 'data/.keep').is_file())
            proxy_sidecar = artifact / f'tokenfold-proxy-{TARGET}.sha256'
            valid_proxy = proxy_sidecar.read_text()
            proxy_sidecar.write_text(f'{"0" * 64}  tokenfold-proxy\n')
            self.assertNotEqual(run(root / 'wrong-proxy').returncode, 0)
            self.assertFalse((root / 'wrong-proxy').exists())
            proxy_sidecar.write_text(valid_proxy)
            archive.write_bytes(archive.read_bytes() + b'tampered')
            bad = root / 'bad'
            self.assertNotEqual(run(bad).returncode, 0)
            self.assertFalse(bad.exists())


if __name__ == '__main__':
    unittest.main()
