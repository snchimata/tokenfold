"""Contract tests for the Tokenfold Python binding."""

import json
from pathlib import Path

import pytest

from tokenfold import _legacy_lowlevel as tokenfold


def test_public_surface_is_the_v2_contract():
    assert tokenfold.Preset.BALANCED is not None
    assert tokenfold.Encoding.TOON is not None
    assert tokenfold.InputFormat.JSON is not None
    assert not hasattr(tokenfold, "CompressionMode")
    assert not hasattr(tokenfold, "LossyPath")
    assert not hasattr(tokenfold, "compress_messages")


def test_compress_returns_bytes_and_v2_receipt():
    result = tokenfold.compress(
        '{ "items": [1, 2, 3] }',
        format=tokenfold.InputFormat.JSON,
        preset=tokenfold.Preset.AGGRESSIVE,
    )
    assert isinstance(result.payload, bytes)
    assert result.text == result.payload.decode("utf-8")
    assert result.report.schema_version == "2.0"
    assert result.report.preset == "aggressive"
    assert result.report.raw["output_encoding"] == "json"


def test_legacy_auto_keeps_its_unchanged_payload_contract():
    payload = b'{ "messages": [{"role": "user", "content": "keep this"}] }'
    for kwargs in ({}, {"format": tokenfold.InputFormat.AUTO}, {"format": "auto"}):
        result = tokenfold.compress(payload, **kwargs)
        assert result.payload == payload
        assert result.report.raw["format"] == "auto"
        assert tokenfold.inspect(payload, **kwargs).raw["format"] == "auto"
    secret = b"sk-TESTONLY0123456789abcdefghijkl"
    redacted = tokenfold.compress(b"fixture: " + secret)
    assert secret not in redacted.payload
    assert redacted.report.raw["format"] == "auto"


def test_inspect_returns_receipt_not_payload():
    receipt = tokenfold.inspect(b"\x00\xff\x01", format=tokenfold.InputFormat.PLAIN_TEXT)
    assert isinstance(receipt, tokenfold.CompressionReport)
    assert receipt.schema_version == "2.0"
    assert not hasattr(receipt, "payload")


def test_toon_round_trip():
    value = {"users": [{"id": 1, "active": True}, {"id": 2, "active": False}]}
    result = tokenfold.compress(
        json.dumps(value), format=tokenfold.InputFormat.JSON, encoding=tokenfold.Encoding.TOON
    )
    assert result.report.raw["encoding"]["roundtrip_verified"] is True
    assert json.loads(tokenfold.decode(result.payload, from_format="toon")) == value


@pytest.mark.parametrize(
    ("raw", "reason"),
    [('{"x":[1,2]}', "token count"), ('{"e":{"d":{"c":{"b":{"a":"hello"}}}}}', "byte size")],
)
def test_toon_compression_rejects_growth(raw, reason):
    with pytest.raises(tokenfold.InvalidInputError, match=reason):
        tokenfold.compress(raw, format=tokenfold.InputFormat.JSON, encoding=tokenfold.Encoding.TOON)


def test_pruning_policy_validation():
    policy = tokenfold.PruningPolicy(keep_ratio=0.5, preserve_paths=["events"])
    assert policy.keep_ratio == 0.5
    assert policy.preserve_paths == ["events"]
    with pytest.raises(tokenfold.ConfigError):
        tokenfold.PruningPolicy(keep_ratio=0)


def test_hard_target_error_contains_receipt():
    with pytest.raises(tokenfold.BudgetUnmetError) as raised:
        tokenfold.compress(
            '{"protected":"content that cannot reach zero tokens"}',
            format="json",
            target_tokens=1,
            require_target=True,
        )
    assert raised.value.receipt.schema_version == "2.0"
    assert raised.value.receipt.raw["budget"]["status"] in {"best_effort", "unreachable"}


@pytest.mark.parametrize("shared_root", [False, True])
def test_pruned_evidence_can_be_retrieved(tmp_path, monkeypatch, shared_root):
    data = tmp_path / "data"
    monkeypatch.setenv("TOKENFOLD_DATA_DIR", str(data))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "xdg"))
    store = None if shared_root else tmp_path / "explicit"
    source = Path(__file__).parents[1] / "examples" / "incident_feed.json"
    result = tokenfold.compress(
        source.read_bytes(),
        format="json",
        target_tokens=50,
        pruning=tokenfold.PruningPolicy(
            keep_ratio=0.05,
            retrieval_store=store,
            retrieval_namespace="py-test",
        ),
    )
    marker = next(
        node["$tf_ref"]
        for node in json.loads(result.payload)["events"]
        if isinstance(node, dict) and "$tf_ref" in node
    )
    assert tokenfold.retrieve(marker, retrieval_store=store, namespace="py-test")
    assert (data / "retrieve" / "py-test").is_dir() == shared_root
    assert not (tmp_path / "xdg" / "tokenfold" / "retrieve").exists()


def test_invalid_inputs_are_typed_errors():
    with pytest.raises(tokenfold.InvalidInputError):
        tokenfold.compress("not json", format="json")
    with pytest.raises(tokenfold.ConfigError):
        tokenfold.compress("text", preset="unknown")
    with pytest.raises(tokenfold.RetrievalError):
        tokenfold.retrieve("0" * 64, retrieval_store=Path("missing-store"))


# --- EP-02: receipt back-compatibility at the binding boundary ----------------
#
# The binding must not manufacture a number for a value the receipt did not contain, and must
# report the schema version it actually read rather than assuming the current one.


FIXTURES = Path(__file__).resolve().parents[1] / "tests" / "fixtures"


def test_an_archived_v1_receipt_is_still_understood_by_the_binding():
    receipt = tokenfold.parse_report(
        (FIXTURES / "compression_report_v1.json").read_bytes()
    )
    assert receipt.schema_version == "1.0"
    assert receipt.original_tokens == 4
    # v1 named the preset `mode`; the binding still surfaces it, under the current field name.
    assert receipt.preset == "balanced"


def test_an_absent_receipt_section_stays_absent_through_the_binding():
    receipt = tokenfold.parse_report(
        (FIXTURES / "compression_report_v1.json").read_bytes()
    )
    raw = receipt.raw
    for key in ("quality", "budget", "retrieval", "pipeline", "ledger"):
        assert raw[key] is None, f"{key} was exposed as a value, not as absent"


def test_an_unknown_receipt_schema_version_is_refused_not_guessed_at():
    value = json.loads((FIXTURES / "compression_report_v2.json").read_text())
    value["schema_version"] = "99.0"
    with pytest.raises(tokenfold.TokenFoldError):
        tokenfold.parse_report(json.dumps(value).encode())


def test_bytes_that_are_not_a_receipt_are_refused():
    with pytest.raises(tokenfold.TokenFoldError):
        tokenfold.parse_report(b"definitely not a receipt")


def test_cross_sdk_v2_receipts_keep_known_fields():
    for suffix, version, tokens in [("", "2.0", 28), ("_1", "2.1", 19), ("_9", "2.9", 27)]:
        report = tokenfold.parse_report((FIXTURES / f"compression_report_v2{suffix}.json").read_bytes())
        assert (report.schema_version, report.compressed_tokens, report.estimator.is_exact) == (version, tokens, True)


def test_cross_sdk_v1_events_keep_known_fields():
    for suffix, version, tokens in [("", "1.0", 118), ("_1", "1.1", 11), ("_9", "1.9", 9)]:
        event = tokenfold.parse_measurement_event((FIXTURES / f"measurement_event_v1{suffix}.json").read_bytes())
        assert (event["schema_version"], event["provider_usage"]["prompt_tokens"]) == (version, tokens)
    assert event["auth_kind"] == "other"
    assert "future_optional" not in event
    assert "future_count" not in event["provider_usage"]
    for data in [b"\xff", b'{}', (FIXTURES / "measurement_event_v1.json").read_bytes().replace(b'"1.0"', b'"2.0"', 1)]:
        with pytest.raises(tokenfold.InvalidInputError):
            tokenfold.parse_measurement_event(data)


def test_measurement_retains_an_exact_large_python_integer():
    event = json.loads((FIXTURES / "measurement_event_v1_1.json").read_bytes())
    event["local_before_tokens"] = 9007199254740993
    assert tokenfold.parse_measurement_event(json.dumps(event).encode())["local_before_tokens"] == 9007199254740993


def test_measurement_feature_digest_is_additive():
    fixture = (FIXTURES / "measurement_event_v1_1.json").read_bytes()
    assert "feature_digest" not in tokenfold.parse_measurement_event(fixture)
    event = json.loads(fixture)
    event["feature_digest"] = "01" * 32
    assert tokenfold.parse_measurement_event(json.dumps(event).encode())["feature_digest"] == event["feature_digest"]


def test_measurement_observe_fields_are_additive():
    fixture = (FIXTURES / "measurement_event_v1_1.json").read_bytes()
    assert "status" not in tokenfold.parse_measurement_event(fixture)
    event = json.loads(fixture)
    event.update(status="observed", projected_saved_tokens=7, local_before_tokens=23, local_after_tokens=23)
    parsed = tokenfold.parse_measurement_event(json.dumps(event).encode())
    assert (parsed["status"], parsed["projected_saved_tokens"], parsed["local_after_tokens"]) == ("observed", 7, 23)


def test_compression_admission_quota_keeps_rows_inline(tmp_path):
    source = (Path(__file__).parents[1] / "examples" / "incident_feed.json").read_bytes()
    pruning = tokenfold.PruningPolicy(keep_ratio=0.05, retrieval_store=tmp_path, retrieval_namespace="quota")
    result = tokenfold.compress(source, format="json", pruning=pruning, retrieval_max_store_bytes=0)
    assert b"$tf_ref" not in result.payload
    assert json.loads(tokenfold.decode(result.payload)) == json.loads(source)
    receipt = tokenfold.inspect(source, format="json", pruning=pruning, retrieval_max_store_bytes=0)
    assert receipt.raw["pruning"]["pruned_items"] == 0
    with pytest.raises(OverflowError):
        tokenfold.compress(source, format="json", retrieval_max_store_bytes=-1)
