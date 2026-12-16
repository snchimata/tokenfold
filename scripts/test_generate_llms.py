"""Exercise the docs generator without changing the checkout or fetching links."""

import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "generate_llms.py"
GUIDES = runpy.run_path(str(SCRIPT))["GUIDES"]


class PublicGuides(unittest.TestCase):
    def test_only_tracked_guides(self):
        subprocess.run(["git", "ls-files", "--error-unmatch", "--",
                        *(f"docs/{name}" for name in GUIDES)],
                       cwd=ROOT, stdout=subprocess.DEVNULL, check=True)
        self.assertEqual(len(set(GUIDES)), len(GUIDES))

    def test_check_is_read_only_and_ignores_unlisted_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts").mkdir()
            script = shutil.copy(SCRIPT, root / "scripts")
            command = [sys.executable, "-I", script]
            for name in GUIDES:
                path = root / "docs" / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(f"# {name}\r\n\r\nExample {name}\r\n".encode())
            (root / "docs" / "internal.md").write_text("# Private\n\nCANARY", encoding="utf-8")
            subprocess.run(command, check=True)
            subprocess.run(command + ["--check"], check=True)
            for name in ("llms.txt", "llms-full.txt"):
                data = (root / name).read_bytes()
                self.assertNotIn(b"CANARY", data)
                self.assertNotIn(b"\r", data)
                for guide in GUIDES:
                    self.assertIn(f"/docs/{guide}".encode(), data)
            self.assertIn(b"Example platform-support.md", data)
            (root / "docs" / GUIDES[0]).write_bytes(b"# platform-support.md\n\nChanged")
            result = subprocess.run(command + ["--check"], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"llms-full.txt", result.stderr)
            self.assertEqual((root / "llms-full.txt").read_bytes(), data)


if __name__ == "__main__":
    unittest.main()
