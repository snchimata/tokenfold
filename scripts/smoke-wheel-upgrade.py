"""Rehearse upgrade and rollback in one disposable Python 3.13 environment."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import venv


ROOT = Path(__file__).resolve().parents[1]


def probe(mode):
    import tokenfold as tf
    from importlib.metadata import version

    fixture = json.loads((ROOT / "tests/fixtures/sdk-fit/core.json").read_bytes())
    folded = Path("legacy.folded")
    stub = Path(tf.__file__).with_name("lowlevel.pyi")
    if mode == "candidate":
        import tomllib
        runtime = ROOT / "packages/tokenfold-select-runtime/pyproject.toml"
        expected = tomllib.loads(runtime.read_text(encoding="utf8"))["project"]["version"]
        assert version("tokenfold") == expected
        assert not stub.exists() and not hasattr(tf, "fit")
        assert tf.prepare({"answer": 42}).output == '{"answer":42}'
        assert tf.restore(folded.read_text(encoding="utf8")) == fixture["original_payload"]
    else:
        assert version("tokenfold") == "0.6.2" and stub.is_file()
        request = tf.Data(fixture["request"]["value"], representation="folded")
        payload = tf.fit(request, target_tokens=100).require_met()
        assert payload == fixture["proposal_payload"]
        if mode == "prior":
            folded.write_bytes(payload.encode())
        assert folded.read_bytes() == payload.encode()
        from tokenfold import lowlevel
        assert lowlevel.decode(folded.read_bytes()) == fixture["original_payload"].encode()
    print(f"{mode}: tokenfold {version('tokenfold')} verified", flush=True)


def rehearse(wheel):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        venv.create(root / "env", with_pip=True)
        python = root / "env" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")

        def run(*args):
            subprocess.run([python, "-I", *args], cwd=root, check=True)

        run("-m", "pip", "download", "--only-binary=:all:", "--no-deps", "--require-hashes",
            "-r", ROOT / "scripts/previous-wheel.txt")
        prior, = root.glob("tokenfold-0.6.2-*.whl")
        for mode, artifact in (("prior", prior), ("candidate", wheel), ("rollback", prior)):
            run("-m", "pip", "install", "--no-index", "--no-deps", "--force-reinstall", artifact)
            run(Path(__file__).resolve(), mode)


if __name__ == "__main__":
    arg, = sys.argv[1:]
    if arg in {"prior", "candidate", "rollback"}:
        probe(arg)
    else:
        rehearse(Path(arg).resolve(strict=True))
