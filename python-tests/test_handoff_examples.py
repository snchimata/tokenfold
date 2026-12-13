"""Run optional framework recipes against the installed wheel, never a provider."""

import os
from importlib.util import find_spec
from pathlib import Path
import subprocess
import sys

import pytest


@pytest.mark.parametrize("framework", ["agents", "crewai", "langgraph"])
def test_handoff_example(framework, tmp_path):
    if find_spec(framework) is None:
        pytest.skip("install python-tests/requirements-handoff.txt")
    example = Path(__file__).resolve().parents[1] / "examples" / f"handoff_{framework}.py"
    code = """
import runpy, sys
attempts = []
def offline(event, args):
    # asyncio creates a loopback socket pair for its Windows wakeup channel.
    if (event == "socket.connect" and sys.platform == "win32"
            and args[1][0] == "127.0.0.1" and sys._getframe(1).f_code.co_name == "_fallback_socketpair"):
        return
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto"}:
        attempts.append(event)
        raise AssertionError(event)
sys.addaudithook(offline)
runpy.run_path(sys.argv[1], run_name="__main__")
assert not attempts, attempts
"""
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "TEMP", "TMP") if k in os.environ}
    (tmp_path / "AppData" / "Local").mkdir(parents=True)
    env.update(CREWAI_STORAGE_DIR=str(tmp_path / "crew"), HOME=str(tmp_path), USERPROFILE=str(tmp_path), LOCALAPPDATA=str(tmp_path),
               APPDATA=str(tmp_path), XDG_DATA_HOME=str(tmp_path))
    result = subprocess.run([sys.executable, "-I", "-B", "-c", code, str(example)],
                            cwd=tmp_path, env=env, capture_output=True, text=True, timeout=60)
    assert result.returncode == 0, result.stderr
    assert "handoff ok" in result.stdout.splitlines()
