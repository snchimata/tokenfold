"""Exercise the internal native 0.7 prepare entry point without changing 0.6 APIs."""

import json
from pathlib import Path

import tokenfold
from tokenfold import _native


def test_private_prepare_uses_the_shared_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare"
    assert not hasattr(tokenfold, "prepare")
    assert not hasattr(tokenfold, "prepare_request")
    fixtures = [fixture for name in ("lossless.json", "modes.json", "requests.json")
                for fixture in json.loads((path / name).read_text(encoding="utf-8"))]
    for fixture in fixtures:
        wire = json.dumps(fixture["call"])
        is_request = "protocol" in fixture["call"]
        prepare = _native._sdk_prepare_request_json if is_request else _native._sdk_prepare_json
        reply = json.loads(prepare(wire))
        for key, expected in fixture["expected"].items():
            assert reply[key] == expected, (fixture["name"], key)
        assert reply["receipt"]["schema_version"] == "2.2"
        assert len(reply["receipt"]["feature_digest"]) == 64
        if reply["mode"] != "optimize":
            assert reply["receipt"]["mode"] == reply["mode"]
            assert reply["receipt"].get("would_save") == reply["would_save"]
        if is_request:
            assert len(reply["receipt"]["units"]) == 1
        assert _without_unit_timing(json.loads(prepare(wire))) == _without_unit_timing(reply)


def _without_unit_timing(reply):
    for unit in reply["receipt"].get("units", []):
        assert isinstance(unit.pop("elapsed_micros"), int)
    return reply
