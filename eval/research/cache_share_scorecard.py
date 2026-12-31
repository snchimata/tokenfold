#!/usr/bin/env python3
"""Score already collected paired provider usage offline; never contacts a provider."""

import argparse
from fractions import Fraction
import hashlib
import json
from pathlib import Path
import re


MAX_BYTES = 1024 * 1024
EMPTY_SHA256 = hashlib.sha256(b"").hexdigest()
PROVIDERS = ("anthropic", "openai")
ARMS = ("direct", "proxy")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def fields(obj, expected):
    require(isinstance(obj, dict) and obj.keys() == set(expected), "missing or unexpected field")


def pin(value, digits=64):
    require(isinstance(value, str) and re.fullmatch(rf"[a-f0-9]{{{digits}}}", value), "invalid digest")
    require(value != EMPTY_SHA256, "empty input")
    return value


def session(provider, arm, seen, namespaces):
    fields(arm, ("source", "session_sha256", "agent", "agent_version", "model", "turns"))
    require(arm["source"] == "live_provider", "provider observations required")
    key = pin(arm["session_sha256"])
    require(key not in seen, "reused session")
    seen.add(key)
    identity = tuple(arm[k] for k in ("agent", "agent_version", "model"))
    require(all(isinstance(x, str) and x.strip() and len(x) <= 128 for x in identity),
            "missing agent, version or model")
    turns = arm["turns"]
    require(isinstance(turns, list) and len(turns) >= 2, "multi-turn observations required")
    counters = {"prompt_tokens", "cache_read_tokens"}
    if provider == "anthropic":
        counters.add("cache_write_tokens")
    turn_fields = counters | {"input_sha256", "prefix_sha256", "response_ok"}
    if namespaces is not None:
        turn_fields.add("namespace_sha256")
    inputs = []
    reads = total = warm_reads = 0
    for turn in turns:
        fields(turn, turn_fields)
        require(turn["response_ok"] is True, "unsuccessful turn")
        require(pin(turn["prefix_sha256"]) == turns[0]["prefix_sha256"], "prefix changed")
        if namespaces is not None:
            namespace = pin(turn["namespace_sha256"])
            require(namespace != key, "session ID is not namespace evidence")
            require(namespace == turns[0]["namespace_sha256"], "namespace changed")
            if not inputs:
                require(namespace not in namespaces, "reused namespace")
                namespaces.add(namespace)
        inputs.append(pin(turn["input_sha256"]))
        # Enforce the same per-counter ceiling as tokenfold-proxy/src/usage.rs.
        require(all(type(turn[k]) is int and 0 <= turn[k] <= 1_000_000_000 for k in counters),
                "invalid provider counter")
        cached = turn["cache_read_tokens"]
        count = turn["prompt_tokens"]
        # Match tokenfold-core models.rs: only Anthropic excludes both reads and writes.
        if provider == "anthropic":
            count += cached + turn["cache_write_tokens"]
        require(0 < count and cached <= count, "inconsistent provider usage")
        reads += cached
        total += count
        if len(inputs) > 1:
            warm_reads += cached
    return identity, tuple(inputs), {"cache_read_tokens": reads, "input_tokens": total}, warm_reads


def score_provider(provider, pairs, seen, namespaces):
    require(isinstance(pairs, list) and len(pairs) == 5, "expected exactly five pairs per provider")
    cases = set()
    identity = None
    totals = {arm: {"cache_read_tokens": 0, "input_tokens": 0} for arm in ARMS}
    baseline_warm_reads = 0
    paired_warm = False
    for pair in pairs:
        fields(pair, ARMS)
        agent, inputs, direct, warm = session(provider, pair["direct"], seen, namespaces)
        other, paired, proxy, proxy_warm = session(provider, pair["proxy"], seen, namespaces)
        if identity is None:
            identity = agent
        require(identity == agent == other, "agent, version or model mismatch")
        require(inputs == paired, "paired inputs differ")
        require(inputs not in cases, "reused workload")
        cases.add(inputs)
        baseline_warm_reads += warm
        paired_warm |= warm > 0 and proxy_warm > 0
        for arm, usage in zip(ARMS, (direct, proxy)):
            for name, count in usage.items():
                totals[arm][name] += count
    direct, proxy = (Fraction(totals[a]["cache_read_tokens"], totals[a]["input_tokens"]) for a in ARMS)
    delta = 100 * (proxy - direct)
    status = "pass" if delta >= -2 else "fail"
    if not baseline_warm_reads or (status == "pass" and not paired_warm):
        status = "inconclusive"
    return {**totals, "pairs": len(pairs), "direct_share": float(direct), "proxy_share": float(proxy),
            "delta_pp": float(delta), "baseline_warm_reads": baseline_warm_reads, "status": status}


def score(report, *, require_isolation=False):
    fields(report, ("schema", "revision", "proxy_sha256", "providers"))
    isolated = report["schema"] == "tokenfold.cache-share.v2"
    require(isolated or (not require_isolation and report["schema"] == "tokenfold.cache-share.v1"),
            "unsupported schema or missing namespace evidence")
    namespaces = set() if isolated else None
    fields(report["providers"], PROVIDERS)
    seen = set()
    return {"revision": pin(report["revision"], 40), "proxy_sha256": pin(report["proxy_sha256"]),
            "providers": {p: score_provider(p, report["providers"][p], seen, namespaces) for p in PROVIDERS}}


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate field")
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--require-isolation", action="store_true", help="require v2 namespace evidence")
    args = parser.parse_args(argv)
    try:
        with args.report.open("rb") as stream:
            body = stream.read(MAX_BYTES + 1)
        require(len(body) <= MAX_BYTES, "oversized report")
        result = score(json.loads(body, object_pairs_hook=unique), require_isolation=args.require_isolation)
    except (OSError, ValueError, RecursionError):
        parser.error("invalid paired provider report")
    print(json.dumps({"report_sha256": hashlib.sha256(body).hexdigest(), **result}, indent=2))
    return 0 if all(p["status"] == "pass" for p in result["providers"].values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
