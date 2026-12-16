"""Keeps README.md's fixture-backed compression claim honest.

The README publishes the exact token counts of the historical low-level API
response example. This test re-measures the historical mode with the installed
binding and fails on drift. It skips when
the repository files are absent (e.g. a wheel-only test run), because then there
is no claim to check.
"""

import json
import hashlib
import re
from pathlib import Path

import pytest

from tokenfold import _legacy_lowlevel as tokenfold

REPO_ROOT = Path(__file__).resolve().parent.parent
README = REPO_ROOT / "README.md"
HISTORY = REPO_ROOT / "docs/benchmarks/history.md"
FIXTURE = REPO_ROOT / "examples" / "api_response.json"
METRICS = REPO_ROOT / "tests" / "fixtures" / "readme_metrics.json"

CLAIM = re.compile(
    r"the bundled (\d+)-record API response fell from ([\d,]+)\s+to\s+([\d,]+) tokens,\s+"
    r"a \*\*([\d.]+)%",
)


def test_readme_fixture_claim_matches_measurement():
    if not (README.is_file() and FIXTURE.is_file()):
        pytest.skip("repository files not present; nothing to check")
    match = CLAIM.search(HISTORY.read_text(encoding="utf-8"))
    assert match is not None, "README fixture claim is missing"

    source = FIXTURE.read_text(encoding="utf-8")
    report = tokenfold.compress(source, format=tokenfold.InputFormat.JSON).report

    claimed = {
        "records": int(match.group(1)),
        "original": int(match.group(2).replace(",", "")),
        "compressed": int(match.group(3).replace(",", "")),
        "pct": float(match.group(4)),
    }
    measured = {
        "records": len(json.loads(source)["results"]),
        "original": report.original_tokens,
        "compressed": report.compressed_tokens,
        "pct": round(report.savings_pct, 1),
    }
    assert claimed == measured, (
        f"README claim {claimed} no longer matches measurement {measured}; "
        "update docs/benchmarks/history.md (and re-run examples/quickstart.ipynb) in this change"
    )
    manifest = json.loads(METRICS.read_text(encoding="utf-8"))
    provenance = manifest["compression"]["api_responses"]
    assert provenance["reduction_pct"] == claimed["pct"]
    assert hashlib.sha256(FIXTURE.read_bytes()).hexdigest() == provenance["sha256"]


INCIDENT_FIXTURE = REPO_ROOT / "examples" / "incident_feed.json"

INCIDENT_ROW = re.compile(
    r"\| (?:Lossless|`--keep-ratio (0\.\d+)`) \| ([\d,]+) \| \*{0,2}([\d.]+)%\*{0,2} "
    r"\| ([\d,]+) \|"
)


def test_readme_incident_table_matches_measurement(tmp_path):
    if not (README.is_file() and INCIDENT_FIXTURE.is_file()):
        pytest.skip("repository files not present; nothing to check")
    claimed = INCIDENT_ROW.findall((REPO_ROOT / "docs/compression-guide.md").read_text(encoding="utf-8"))
    assert claimed, "README incident-feed table is missing"

    source = INCIDENT_FIXTURE.read_text(encoding="utf-8")
    measured = []
    for ratio, *_ in claimed:
        if not ratio:  # the Lossless row
            report = tokenfold.compress(source, format=tokenfold.InputFormat.JSON).report
            kept = len(json.loads(source)["events"])
        else:
            result = tokenfold.compress(
                source,
                format=tokenfold.InputFormat.JSON,
                pruning=tokenfold.PruningPolicy(
                    keep_ratio=float(ratio), retrieval_store=tmp_path / ratio
                ),
            )
            report = result.report
            kept = sum(
                1 for e in json.loads(result.payload)["events"] if "$tf_ref" not in e
            )
        measured.append(
            (ratio, f"{report.compressed_tokens:,}", f"{report.savings_pct:.1f}", f"{kept}")
        )
    assert claimed == measured, (
        f"README incident-feed table {claimed} no longer matches measurement {measured}; "
        "update docs/benchmarks/history.md (and re-run examples/quickstart.ipynb) in this change"
    )


def test_every_headline_metric_has_versioned_provenance():
    if not README.is_file():
        pytest.skip("repository files not present; nothing to check")
    manifest = json.loads(METRICS.read_text(encoding="utf-8"))
    readme = HISTORY.read_text(encoding="utf-8")
    compression = manifest["compression"]
    for name, build in (("native_json", "native"), ("search_rag", "native"), ("api_responses", "legacy")):
        row = compression[name]
        assert row["build"] == build
        pins = manifest["measurement_builds"][build]
        assert re.fullmatch("[a-f0-9]{40}", pins["source_commit"])
        assert re.fullmatch("[a-f0-9]{64}", pins["cargo_lock_sha256"])
        assert pins["tokenizer"] == "tiktoken-rs 0.7.0 / o200k_base"
        assert pins["environment"] and pins["build"] == "cargo build --release --locked -p tokenfold-cli"
        assert hashlib.sha256((REPO_ROOT / row["fixture"]).read_bytes()).hexdigest() == row["sha256"]
        assert round(100 * (1 - row["compressed_tokens"] / row["original_tokens"]), 1) == row["reduction_pct"]
    native = compression["native_json"]
    assert f"**{native['reduction_pct']:.1f}% fewer local tokens**" in readme
    assert f"{native['original_tokens']:,} -> {native['compressed_tokens']:,}; whitespace only" in readme
    assert f"{compression['search_rag']['reduction_pct']:.1f}% fewer tokens" in readme
    assert f"**{compression['api_responses']['reduction_pct']:.1f}% on the API response, lossless**" in readme
    historical = manifest["historical_unreproduced"]["repetitive_json"]["reduction_pct"]
    assert f"historical **{historical:.1f}%** result" in readme
    for budget, values in manifest["select"]["budgets"].items():
        ratio = str(int(float(budget) * 100))
        row = re.compile(
            rf"\| {ratio}% \| \*\*{values['task_success']:.1f}%\*\* \| "
            rf"{values['kompress_native']:.1f}% \| "
            rf"{values['kompress_relevance']:.1f}% \| "
            rf"{values['bm25']:.1f}% \| "
            rf"\*\*\+{values['lift_vs_best_pp']:.1f} pp\*\* \|"
        )
        assert row.search(readme), f"README Select metric row for {ratio}% is missing or stale"
    revision = manifest["select"]["model_revision"]
    assert revision in manifest["select"]["source"]


def test_provider_comparison_matches_checked_in_report():
    if not README.is_file():
        pytest.skip("repository files not present; nothing to check")
    manifest = json.loads(METRICS.read_text(encoding="utf-8"))["provider_comparison"]
    report = json.loads((REPO_ROOT / manifest["source"]).read_text(encoding="utf-8"))
    totals = report["totals"]
    assert report["source_commit"] == manifest["source_commit"]
    assert report["headroom_revision"] == manifest["headroom_revision"]
    assert len(report["files"]) == manifest["fixtures"]
    assert totals["tokenfold_wins"] == manifest["tokenfold_wins"]
    assert totals["original_tokens"] == manifest["original_tokens"]
    assert totals["tokenfold"]["tokens"] == manifest["tokenfold_tokens"]
    assert totals["headroom"]["tokens"] == manifest["headroom_tokens"]
    assert sum(row["tokenfold"]["exact_recovery"] for row in report["files"]) == manifest[
        "tokenfold_exact_recovery"
    ]
    assert sum(row["headroom"]["json_value_equal"] for row in report["files"]) == manifest[
        "headroom_value_equal"
    ]
    readme = HISTORY.read_text(encoding="utf-8")
    assert (
        f"| Six-fixture corpus | {manifest['original_tokens']:,} | "
        f"**{manifest['tokenfold_tokens']:,} (33.3% saved)** | "
        f"{manifest['headroom_tokens']:,} (2.0%) |"
    ) in readme


def test_toon_comparison_matches_checked_in_report():
    manifest = json.loads(METRICS.read_text(encoding="utf-8"))["toon_comparison"]
    report = json.loads((REPO_ROOT / manifest["source"]).read_text(encoding="utf-8"))
    totals = report["totals"]
    assert report["source_commit"] == manifest["source_commit"]
    assert report["toon_cli_version"] == manifest["toon_cli_version"]
    assert len(report["files"]) == manifest["fixtures"]
    assert totals["compact_json"]["tokens"] == manifest["compact_json_tokens"]
    assert totals["tokenfold"]["tokens"] == manifest["tokenfold_tokens"]
    assert totals["toon"]["tokens"] == manifest["toon_tokens"]
    assert totals["tokenfold"]["wins_vs_toon"] == manifest["tokenfold_wins"]
    readme = HISTORY.read_text(encoding="utf-8")
    assert (
        f"| **Tokenfold JSON** | **{manifest['tokenfold_tokens']:,}** | "
        "**21.3% fewer** |"
    ) in readme
    assert (
        f"| Official TOON CLI {manifest['toon_cli_version']} | "
        f"{manifest['toon_tokens']:,} | 8.6% fewer |"
    ) in readme


def test_readme_is_ascii():
    text = README.read_text(encoding="utf-8")
    assert text.isascii(), "README.md contains non-ASCII characters"
