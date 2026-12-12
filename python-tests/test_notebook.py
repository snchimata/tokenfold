"""Compile the historical notebook and exercise the public 0.7 tour offline."""
import ast
import builtins
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


def cells(name):
    return json.loads((ROOT / "examples" / name).read_bytes())["cells"]


def test_historical_notebook_sources_keep_select_approval_explicit():
    archived = cells("quickstart-0.6.ipynb")
    assert "tokenfold==0.6.2" in "".join(archived[0]["source"])
    blocks = ["".join(cell["source"]) for cell in archived if cell["cell_type"] == "code"]
    for index, source in enumerate(blocks):
        ast.parse(source, filename=f"archived-cell-{index}")
    select = next(source for source in blocks if "RUN_SELECT_V3 =" in source)
    for option in ("TOKENFOLD_RUN_SELECT", "TOKENFOLD_SELECT_RUNTIME_CONFIG", "allow_selection=True", "experimental=True"):
        assert option in select


def test_public_notebook_executes_without_provider_imports_or_dispatch(monkeypatch):
    monkeypatch.chdir(ROOT)
    original = builtins.__import__
    forbidden = {"openai", "anthropic", "torch", "transformers", "peft", "huggingface_hub",
                 "tokenfold_select", "tokenfold_select_v3", "onnxruntime", "tokenizers"}

    def offline_import(name, *args, **kwargs):
        assert name.split(".")[0] not in forbidden, name
        return original(name, *args, **kwargs)

    namespace = {"__name__": "__main__"}
    with patch("builtins.__import__", offline_import), \
         patch("subprocess.run", side_effect=AssertionError("unexpected child")), \
         redirect_stdout(io.StringIO()):
        for index, cell in enumerate(cells("quickstart.ipynb")):
            if cell["cell_type"] == "code":
                assert cell["outputs"] == []
                exec(compile("".join(cell["source"]), f"notebook-cell-{index}", "exec"), namespace)
    assert namespace["decision"].budget_status == "met"
    assert namespace["observed"].output == namespace["source"]
    assert namespace["prepared"].output is namespace["request"]
