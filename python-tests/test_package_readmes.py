"""Exercise the public Python package README against the installed SDK."""
import ast
import importlib.metadata
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]


def test_python_readme_quickstarts_run_with_the_installed_sdk(tmp_path):
    readme = (ROOT / "crates/tokenfold-py/README.md").read_text(encoding="utf8")
    examples = re.findall(r"```python\n(.*?)\n```", readme, re.DOTALL)
    assert len(examples) == 3
    for example in examples:
        ast.parse(example)
    for example in examples[:2]:
        subprocess.run([sys.executable, "-I", "-c", example], cwd=tmp_path, check=True)
    assert "experimental=True" in examples[2] and "allow_selection=True" in examples[2]


def test_python_wheel_includes_the_public_readme_and_project_links():
    metadata = importlib.metadata.metadata("tokenfold")
    readme = (ROOT / "crates/tokenfold-py/README.md").read_text(encoding="utf8")
    assert metadata.get_payload().strip() == readme.strip()
    assert metadata["Description-Content-Type"].startswith("text/markdown")
    assert "retrieval" in metadata["Keywords"]
    links = metadata.get_all("Project-URL") or []
    assert "Repository, https://github.com/snchimata/tokenfold" in links
    assert any(link.startswith("Documentation, https://") for link in links)
