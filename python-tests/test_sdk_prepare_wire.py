"""Exercise the internal native 0.7 prepare entry point without changing 0.6 APIs."""

import json
from pathlib import Path

import tokenfold
from tokenfold import _native


def test_private_prepare_uses_the_shared_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/lossless.json"
    assert not hasattr(tokenfold, "prepare")
    for fixture in json.loads(path.read_text(encoding="utf-8")):
        wire = json.dumps(fixture["call"])
        raw = _native._sdk_prepare_json(wire)
        reply = json.loads(raw)
        for key, expected in fixture["expected"].items():
            assert reply[key] == expected, (fixture["name"], key)
        assert reply["receipt"]["schema_version"] == "2.2"
        assert len(reply["receipt"]["feature_digest"]) == 64
        assert _native._sdk_prepare_json(wire) == raw
