"""Verify a real benchmark runner and its deterministic, non-timing outputs."""

import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

RUN = Path(__file__).with_name("run")


def invoke(seed, env=None):
    return subprocess.run(
        [sys.executable, str(RUN), "--seed", seed], capture_output=True, check=False, env=env
    )


def report(seed, env=None):
    out = invoke(str(seed), env)
    assert out.returncode == 0, out.stderr.decode(errors="replace")
    value = json.loads(out.stdout)
    assert value["schema_version"] == "1.0"
    assert value["profile"] == "seeded_smoke"
    assert value["seed"] == seed
    assert value["passed"] is True
    cases = value["cases"]
    assert set(cases) == {"command_output", "structured_json"}
    for case in cases.values():
        assert 0 < case["input_bytes"] < 100_000
        assert len(case["input_sha256"]) == 64
        assert case["estimator"]["backend"] == "tiktoken"
        assert case["estimator"]["model"]
        assert case["estimator"]["is_exact"] is True
        assert 0 < case["compressed_tokens"] <= case["original_tokens"]
        saved = 1 - case["compressed_tokens"] / case["original_tokens"]
        assert abs(case["savings_ratio"] - saved) < 1e-8
        ordered = sorted(case["latency_samples_ms"])
        n = value["samples"]
        assert len(ordered) == n and 0 < ordered[0]
        assert case["p50_ms"] == ordered[(n * 50 + 99) // 100 - 1]
        assert case["p95_ms"] == ordered[(n * 95 + 99) // 100 - 1]
        assert 0 < case["peak_additional_live_bytes"] <= case["allocated_bytes"]
    return cases


def main():
    first = report(42)
    with TemporaryDirectory() as config:
        Path(config, "models.toml").write_text("deliberately invalid override\n", encoding="utf-8")
        replay = report(42, {**os.environ, "TOKENFOLD_CONFIG_DIR": config})
    different = report(43)
    for name in first:
        for key in ("input_sha256", "original_tokens", "compressed_tokens", "savings_ratio"):
            assert first[name][key] == replay[name][key], (name, key)
        assert first[name]["input_sha256"] != different[name]["input_sha256"], name
    for seed in ("-1", str(2**64)):
        invalid = invoke(seed)
        assert invalid.returncode == 2 and not invalid.stdout
        assert b"unsigned 64-bit" in invalid.stderr
    print("Seeded benchmark: real counters, memory, and deterministic fixture checks passed")


if __name__ == "__main__":
    main()
