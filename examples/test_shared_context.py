"""Installed-SDK smoke for the optional SharedContext recipes."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest


EXAMPLE = Path(__file__).with_name("shared_context.py")
OFFLINE_RUN = """
import runpy, sys

def offline(event, args):
    # CPython 3.11 on Windows uses a numeric loopback pair for asyncio wakeups.
    if event == "socket.connect" and isinstance(args[1], tuple) and args[1][0] in {"127.0.0.1", "::1"}:
        return
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto"}:
        raise AssertionError(f"Unexpected non-loopback network operation: {event}")

sys.addaudithook(offline)
del sys.argv[0]
runpy.run_path(sys.argv[0], run_name="__main__")
"""


class SharedContextExamples(unittest.TestCase):
    def test_help_does_not_require_frameworks(self):
        result = subprocess.run(
            [sys.executable, str(EXAMPLE), "--help"], capture_output=True,
            text=True, check=True, timeout=10,
        )
        for name in ("crewai", "langgraph", "agents"):
            self.assertIn(name, result.stdout)

    def test_recipes_handoff_without_network(self):
        for name in ("crewai", "langgraph", "agents"):
            with self.subTest(framework=name):
                if not all(importlib.util.find_spec(m) for m in ("tokenfold", name)):
                    self.skipTest(f"Requires installed Tokenfold SDK and {name}")
                result = subprocess.run(
                    [sys.executable, "-I", "-c", OFFLINE_RUN, str(EXAMPLE), name],
                    capture_output=True, text=True, timeout=45,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout.splitlines()[-1]), {
                    "incident": "example-42",
                    "observations": ["disk healthy", "cache warm"],
                })
