"""Exercise the internal native 0.7 prepare entry point without changing 0.6 APIs."""

import json
from pathlib import Path

import tokenfold
from tokenfold import _native


def test_private_prepare_uses_the_shared_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare"
    assert not hasattr(tokenfold, "prepare")
    fixtures = json.loads((path / "lossless.json").read_text(encoding="utf-8"))
    fixtures += json.loads((path / "modes.json").read_text(encoding="utf-8"))
    for fixture in fixtures:
        wire = json.dumps(fixture["call"])
        raw = _native._sdk_prepare_json(wire)
        reply = json.loads(raw)
        for key, expected in fixture["expected"].items():
            assert reply[key] == expected, (fixture["name"], key)
        assert reply["receipt"]["schema_version"] == "2.2"
        assert len(reply["receipt"]["feature_digest"]) == 64
        if reply["mode"] != "optimize":
            assert reply["receipt"]["mode"] == reply["mode"]
            assert reply["receipt"].get("would_save") == reply["would_save"]
        assert _native._sdk_prepare_json(wire) == raw
