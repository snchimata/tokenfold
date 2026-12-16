"""Check dev container pins from CI, and the installed tools after creation."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib


def require(condition, message):
    if not condition:
        raise SystemExit(message)


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--pins-only", action="store_true")
args = parser.parse_args()
here = Path(__file__).resolve().parent
root = here.parent
dockerfile = (here / "Dockerfile").read_text()
config = json.loads((here / "devcontainer.json").read_bytes())
ci = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
rust = tomllib.loads((root / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
node = re.search(r"node: \[(\d+),", ci)[1]
project = tomllib.loads((root / "crates/tokenfold-py/pyproject.toml").read_text(encoding="utf-8"))["project"]
python = re.fullmatch(r">=(\d+\.\d+)", project["requires-python"])[1]
maturin = re.search(r"maturin==([\d.]+)", (root / "scripts/build-musl-sdk.sh").read_text())[1]

require(config["containerUser"] == config["remoteUser"] == "developer", "expected developer user")
for image in (f"rust:{rust}-bookworm", f"node:{node}-bookworm-slim"):
    require(re.search(rf"^FROM {re.escape(image)}@sha256:[0-9a-f]{{64}}\b", dockerfile, re.M),
            f"missing pinned image: {image}")
for package in (f"python{python}-dev", f"python{python}-venv", f"maturin=={maturin}"):
    require(package in dockerfile, f"missing dependency: {package}")

if not args.pins_only:
    require(os.getuid() != 0, "run as developer")
    require(sys.version.startswith(python + "."), "unexpected Python")
    for command, prefix in (("rustc", f"rustc {rust}."), ("node", f"v{node}."),
                            ("maturin", f"maturin {maturin}")):
        version = subprocess.check_output([command, "--version"], text=True).strip()
        require(version.startswith(prefix), f"unexpected version: {version}")
    for command in (["cargo", "fmt"], ["cargo", "clippy"], ["npm"]):
        subprocess.run([*command, "--version"], check=True)
print(f"Tokenfold dev container: Rust {rust}, Node {node}, Python {python}, maturin {maturin}")
