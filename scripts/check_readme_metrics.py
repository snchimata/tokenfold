"""Replay README compression rows using the built CLI (optional second CLI: 0.6.2)."""

import json
import os
from pathlib import Path
import subprocess
import sys

manifest = json.loads(Path("tests/fixtures/readme_metrics.json").read_text(encoding="utf-8"))
for name, row in manifest["compression"].items():
    args = ["inspect", row["fixture"], "--format", "json", "--receipt-format", "json"]
    if name == "search_rag":
        args.extend(["--prune", "--keep-ratio", "0.02"])
    assert row["command"] == "target/release/tokenfold " + " ".join(args)
    legacy = row["build"] == "legacy"
    if legacy and len(sys.argv) < 3:
        continue
    receipt = json.loads(subprocess.check_output(
        [sys.argv[2 if legacy else 1], *args],
        env={**os.environ, "TOKENFOLD_ANALYTICS_ENABLED": "false"},
    ))
    assert receipt["estimator"]["model"] == "o200k_base" and receipt["estimator"]["is_exact"]
    for field in ("original_tokens", "compressed_tokens"):
        assert receipt[field] == row[field], (name, field, receipt[field], row[field])
    assert round(receipt["savings_pct"], 1) == row["reduction_pct"], name
    print(name, receipt["original_tokens"], "->", receipt["compressed_tokens"])
