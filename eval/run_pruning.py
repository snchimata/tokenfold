"""Offline executable downstream pilot. See pruning_protocol.md before running."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
from time import perf_counter

from pruning_tasks import solve, tasks


def evaluate(binary, root, task):
    task_id, question, source, expected = task
    config = root / "config.toml"
    config.write_text(f'[retrieval]\nbackend = "filesystem"\nstore_path = {json.dumps(str(root / "store"))}\n')

    def cli(*args, data=b""):
        return subprocess.run(
            [binary, "--config", config, *args], input=data, capture_output=True,
            cwd=root, check=True, timeout=60,
            env={**os.environ, "TOKENFOLD_ANALYTICS_ENABLED": "false"},
        )

    def exact(receipt):
        if not receipt["estimator"]["is_exact"] or receipt["estimator"]["model"] != "o200k_base":
            raise ValueError("expected exact o200k_base")
        return receipt["original_tokens"]

    def score(document, start):
        answer = solve(task_id, document)
        return dict(answer=answer, critical_failure=answer != expected,
                    elapsed_ms=round(1000 * (perf_counter() - start), 3))

    payload = source.encode()
    start = perf_counter()
    original = json.loads(payload)
    baseline = score(original, start)
    arms = {"original": baseline}
    for mode, flags in (("lossless", []), ("pruned", ["--prune", "--keep-ratio", "0.35"])):
        start = perf_counter()
        proc = cli("compress", "--format", "json", *flags, data=payload)
        doc = json.loads(proc.stdout)
        arm = score(doc, start)
        receipt = json.loads(proc.stderr)
        if baseline.setdefault("tokens", exact(receipt)) != receipt["original_tokens"]:
            raise ValueError("input counts differ")
        arm.update(tokens=receipt["compressed_tokens"], value_equal=doc == original)
        arms[mode] = arm

    start = perf_counter()
    retrieved = []
    dropped = []
    for index, row in enumerate(doc["results"]):
        if "$tf_ref" in row:
            value = json.loads(cli("retrieve", row["$tf_ref"]["hash"]).stdout)
            doc["results"][index] = value
            retrieved.append(value)
            dropped.append(index)
    retrieval_ms = round(1000 * (perf_counter() - start), 3)
    recovery = score(doc, start)
    bundle = json.dumps(retrieved, separators=(",", ":")).encode()
    extra = exact(json.loads(cli("inspect", "--format", "json", data=bundle).stdout)) if retrieved else 0
    recovery.update(tokens=arm["tokens"] + extra, retrieval_tokens=extra,
                    retrieval_ms=retrieval_ms, value_equal=doc == original)
    recovery["elapsed_ms"] = round(recovery["elapsed_ms"] + arm["elapsed_ms"], 3)
    arms["recovered"] = recovery
    return dict(id=task_id, question=question, expected=expected,
                sha256=hashlib.sha256(payload).hexdigest(), dropped_indices=dropped, arms=arms)


def main(binary, verbose):
    rows = []
    for task in tasks(verbose):
        with tempfile.TemporaryDirectory() as tmp:
            rows.append(evaluate(binary, Path(tmp), task))
    if len({r["id"] for r in rows}) != 5 or len(rows) != 5:
        raise ValueError("incomplete pilot")
    failures = {mode: [r["id"] for r in rows if r["arms"][mode]["critical_failure"]]
                for mode in rows[0]["arms"]}
    invalid = [r["id"] for r in rows if not r["dropped_indices"]
               or r["arms"]["pruned"]["tokens"] >= r["arms"]["lossless"]["tokens"]
               or not all(r["arms"][m]["value_equal"] for m in ("lossless", "recovered"))]
    pins = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in (
        binary, Path(__file__), Path(__file__).with_name("pruning_tasks.py"),
        Path(__file__).with_name("pruning_protocol.md"))}
    print(json.dumps(dict(verbose_trace=verbose, sha256=pins, python=sys.version, platform=platform.platform(),
                          tokenizer="o200k_base", keep_ratio=0.35, repetitions=1,
                          critical_failures=failures, failed_controls=invalid,
                          pilot_pass=not invalid and not any(failures.values()), cases=rows), indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--verbose-trace", action="store_true")
    args = parser.parse_args()
    main(args.binary.resolve(strict=True), args.verbose_trace)
