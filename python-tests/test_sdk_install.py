"""Checks that must work without the checkout, model packages or network."""
import importlib.metadata
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib

from packaging.requirements import Requirement
from packaging.tags import parse_tag
from packaging.version import Version


def test_installed_offline_base_operation(tmp_path):
    code = r'''
import builtins, json, os, sys
original = builtins.__import__
forbidden = {"openai", "anthropic", "torch", "transformers", "tokenizers", "huggingface_hub", "tokenfold_select_runtime", "tokenfold_select", "tokenfold_select_v3"}
def guarded(name, *args, **kwargs):
    assert name.split(".")[0] not in forbidden, name
    return original(name, *args, **kwargs)
builtins.__import__ = guarded
def offline(event, args):
    assert event not in {"socket.connect", "socket.getaddrinfo", "socket.bind", "subprocess.Popen", "os.system"}, event
sys.addaudithook(offline)
import tokenfold
from tokenfold import lowlevel
assert not hasattr(tokenfold, "fit") and not hasattr(lowlevel, "compress")
assert lowlevel.detect('{"x":1}') == "json"
assert lowlevel.detect(b"\x00\xff") == "binary"
decision = tokenfold.prepare("offline text", target_tokens=20, require_target=True)
assert decision.output == tokenfold.restore("offline text") == "offline text"
assert lowlevel.parse_report(json.dumps(decision.receipt)).schema_version == "2.2"
assert tokenfold.stats().calls == 1
for key in ("TOKENFOLD_DATA_DIR", "TOKENFOLD_CONFIG_DIR"):
    assert not os.path.exists(os.environ[key])
print(tokenfold.__file__)
'''
    env = {**os.environ, "TOKENFOLD_DATA_DIR": str(tmp_path / "data"),
           "TOKENFOLD_CONFIG_DIR": str(tmp_path / "config"), "TOKENFOLD_SDK_OFF": "0"}
    completed = subprocess.run([sys.executable, "-I", "-B", "-c", code], cwd=tmp_path, env=env,
                               text=True, capture_output=True, check=True)
    assert "site-packages" in completed.stdout
    assert "crates/tokenfold-py/python" not in completed.stdout.replace("\\", "/")


def test_installed_metadata_typing_and_abi():
    distribution = importlib.metadata.distribution("tokenfold")
    assert distribution.metadata["Requires-Python"] == ">=3.11"
    names = {str(path).replace("\\", "/") for path in distribution.files}
    assert "tokenfold/py.typed" in names and "tokenfold/_native.pyi" in names
    assert "tokenfold/types.py" in names
    assert any(path.endswith("/LICENSE") for path in names)
    assert not any("torch" in requirement.lower() for requirement in distribution.requires or ())
    wheel = distribution.read_text("WHEEL")
    tags = {tag for line in wheel.splitlines() if line.startswith("Tag: ")
            for tag in parse_tag(line.removeprefix("Tag: "))}
    assert {(tag.interpreter, tag.abi) for tag in tags} == {("cp311", "abi3")}


def test_missing_native_wheel_component_fails_at_import(tmp_path):
    from tokenfold import __file__ as installed

    package = tmp_path / "tokenfold"
    package.mkdir()
    shutil.copyfile(installed, package / "__init__.py")
    code = """
import sys
sys.path.insert(0, sys.argv[1])
try:
    import tokenfold
except ImportError as error:
    assert type(error) is ImportError
    assert 'Install a supported tokenfold wheel' in str(error)
else:
    raise AssertionError("the package loaded without the core")
"""
    subprocess.run([sys.executable, "-I", "-B", "-c", code, str(tmp_path)], check=True)


def test_installed_precise_typing_fixtures(tmp_path):
    import shutil
    fixtures = Path(__file__).parent / "typing"
    for name in ("sdk_valid.py", "sdk_invalid.py"):
        shutil.copyfile(fixtures / name, tmp_path / name)
    checked = subprocess.run([sys.executable, "-m", "pyright", "--pythonpath", sys.executable, "--outputjson", "sdk_valid.py", "sdk_invalid.py"], cwd=tmp_path, text=True, capture_output=True, check=False)
    diagnostics = json.loads(checked.stdout)
    errors = [item for item in diagnostics["generalDiagnostics"] if item["severity"] == "error"]
    assert checked.returncode == 1
    assert all(Path(item["file"]).name == "sdk_invalid.py" for item in errors)
    assert {item["range"]["start"]["line"] for item in errors} == {1, 2, 3, 4, 5}
    assert diagnostics["summary"]["warningCount"] == 0


def test_installed_version_and_select_extra_match_release_metadata():
    distribution = importlib.metadata.distribution("tokenfold")
    root = Path(__file__).resolve().parents[1]
    with (root / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    assert distribution.version == str(Version(version))
    with (root / "crates/tokenfold-py/pyproject.toml").open("rb") as manifest:
        (select,) = tomllib.load(manifest)["project"]["optional-dependencies"]["select"]
    assert [Requirement(item) for item in distribution.requires or []] == [
        Requirement(f'{select}; extra == "select"')
    ]


def test_installed_examples(tmp_path):
    examples = Path(__file__).resolve().parents[1] / "examples"
    for name, expected in (("sdk_fit.py", '{"answer":42,"source":"example"}'),
                           ("quickstart.py", "== explicit folded ==")):
        completed = subprocess.run([sys.executable, "-I", str(examples / name)],
                                   cwd=tmp_path, text=True, capture_output=True, check=True)
        assert expected in completed.stdout
