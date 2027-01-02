"""Reproduce the 0.7.1 offline rehearsal. No model calls or dataset downloads."""
import json
from pathlib import Path

import accuracy
import contextdoctor as cd


ROOT = Path(__file__).resolve().parents[1]


def snapshot():
    files = ["eval/accuracy.py", "eval/contextdoctor.py", "eval/research/cache_share_scorecard.py",
             "eval/research/test_cache_share_scorecard.py", "eval/phase1.py"]
    for name in ("json_minify", "log_field_fold", "json_field_fold", "json_value_dict"):
        files.extend(p.relative_to(ROOT).as_posix() for p in sorted((ROOT / "tests/golden" / name).glob("*.*")))
    hashes = {name: cd.hash_bytes((ROOT / name).read_bytes()) for name in files}
    proxy = (ROOT / "crates/tokenfold-proxy/tests/proxy.rs").read_bytes()
    start = proxy.index(b"fn dense_counts_and_explicit_folds_restore_both_tool_routes()")
    end = proxy.index(b"\n#[test]", start)
    hashes["proxy.rs::dense_counts_and_explicit_folds_restore_both_tool_routes"] = cd.hash_bytes(proxy[start:end])
    sizes = {}
    for n in (100, 246, 247, 250, 2500):
        lower = accuracy.delta_interval(0, 0, n)[0]
        sizes[str(n)] = {"zero_discordance_lower_pp": round(100 * lower, 6),
                         "meets_minus_2pp": lower >= -0.02, "two_model_attempts": 4 * n}
    plan = {"seed": 71, "workers": 2, "block_size": 10}
    rows = accuracy.balanced_schedule([f"synthetic-{i}" for i in range(2500)], **plan)
    return {"base": "597dc8e689943e486e38847fe2028d919341aaca", "sha256": hashes,
            "per_compressor": sizes, "rehearsal": {**plan, "pairs": len(rows),
                                                   "schedule_hash": cd.canonical_digest(rows)}}


if __name__ == "__main__":
    frozen = json.loads(Path(__file__).with_suffix(".json").read_text(encoding="utf-8"))
    if snapshot() != frozen:
        raise SystemExit("0.7.1 rehearsal differs from phase1.json; review before using it")
    print("0.7.1 offline rehearsal matches phase1.json (synthetic only)")
