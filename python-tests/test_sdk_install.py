"""Checks that must work without the checkout, model packages or network."""
import hashlib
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
forbidden = {"litellm", "agno", "autogen_core", "crewai", "strands", "langchain_core", "langgraph", "langsmith", "openai", "anthropic", "torch", "transformers", "tokenizers", "huggingface_hub", "tokenfold_select_runtime", "tokenfold_select", "tokenfold_select_v3"}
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


def test_default_installed_provider_calls_do_not_load_model_overrides(tmp_path):
    config = tmp_path / "config"
    config.mkdir()
    invalid = config / "models.toml"
    invalid.write_text("fixture_invalid = [", encoding="utf-8")
    code = r'''
import os, sys
from types import SimpleNamespace

def offline(event, args):
    assert event not in {"socket.connect", "socket.getaddrinfo", "socket.bind", "subprocess.Popen", "os.system"}, event
    if event == "open":
        flags = args[2]
        assert not flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND), event
sys.addaudithook(offline)
from tokenfold import InputError, Tokenfold

source = '{ "rows" : [ 1, 2, 3, 4, 5 ] }'
body = {"model": "gpt-4o", "messages": [
    {"role": "user", "content": "offline fixture"},
    {"role": "assistant", "tool_calls": [{"id": "one", "type": "function",
                                         "function": {"name": "read", "arguments": "{}"}}]},
    {"role": "tool", "tool_call_id": "one", "content": source},
]}
class Chat:
    def __init__(self):
        self.chat = SimpleNamespace(completions=SimpleNamespace(create=self.send))
    def copy(self):
        return Chat()
    def send(self, **kwargs):
        return kwargs

with Tokenfold() as tf:
    direct = tf.prepare_request(body, protocol="openai_chat")
    assert direct.changed and direct.exact, direct.reason
    assert direct.output["messages"][-1]["content"] == '{"rows":[1,2,3,4,5]}'
    wrapped = tf.wrap(Chat()).chat.completions.create(**body)
    assert wrapped["messages"][-1]["content"] == direct.output["messages"][-1]["content"]
    assert body["messages"][-1]["content"] == source
    try:
        tf.prepare("fixture", model="gpt-4o")
    except InputError as error:
        assert error.code == "bad_option"
        assert "models.toml" not in str(error)
    else:
        raise AssertionError("explicit model must still consult the configured registry")
'''
    env = {**os.environ, "TOKENFOLD_CONFIG_DIR": str(config), "TOKENFOLD_DATA_DIR": str(tmp_path / "data"),
           "TOKENFOLD_SDK_OFF": "0"}
    checked = subprocess.run([sys.executable, "-I", "-B", "-c", code], cwd=tmp_path, env=env,
                             capture_output=True, text=True, timeout=20)
    assert checked.returncode == 0, checked.stderr
    assert tuple(config.iterdir()) == (invalid,)
    assert invalid.read_text(encoding="utf-8") == "fixture_invalid = ["
    assert not (tmp_path / "data").exists()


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

    # Only the wheel jobs have a selected archive; sdists are built by pip.
    if target := os.environ.get("TOKENFOLD_WHEEL_TARGET"):
        import tokenfold
        from tokenfold import _native

        dist = Path(__file__).resolve().parents[1] / "dist"
        (archive,) = dist.glob("*.whl")
        source = json.loads(distribution.read_text("direct_url.json"))
        assert source["archive_info"]["hashes"]["sha256"] == hashlib.sha256(archive.read_bytes()).hexdigest()
        for module in (tokenfold, _native):
            path = Path(module.__file__).resolve()
            name = f"tokenfold/{path.name}"
            assert name in names and path == distribution.locate_file(name).resolve()
        if target.endswith("-unknown-linux-gnu"):
            arch = target.removesuffix("-unknown-linux-gnu")
            assert {tag.platform for tag in tags} <= {f"manylinux2014_{arch}", f"manylinux_2_17_{arch}"}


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
        extras = tomllib.load(manifest)["project"]["optional-dependencies"]
    assert set(extras) == {"agno", "autogen", "crewai", "langchain", "litellm", "select", "strands"}
    assert sorted(str(Requirement(item)) for item in distribution.requires or []) == sorted(
        str(Requirement(f'{item}; extra == "{name}"'))
        for name, items in extras.items() for item in items
    )


def test_installed_examples(tmp_path):
    examples = Path(__file__).resolve().parents[1] / "examples"
    for name, expected in (("sdk_fit.py", '{"answer":42,"source":"example"}'),
                           ("quickstart.py", "== explicit folded ==")):
        completed = subprocess.run([sys.executable, "-I", str(examples / name)],
                                   cwd=tmp_path, text=True, capture_output=True, check=True)
        assert expected in completed.stdout
