"""Check public SDK exports and the native byte-level wire contract."""

import json
from pathlib import Path

import pytest

import tokenfold
from tokenfold import _native


@pytest.mark.parametrize(("kind", "folded"), [("search", False), ("search", True), ("structured", True)])
def test_responses_fold_preserves_prefix_and_restores_each_output(kind, folded):
    from hashlib import sha256

    fixture = Path(__file__).resolve().parents[1] / f"eval/research/replay_holdouts/codex-{kind}.json"
    case = json.loads(fixture.read_bytes())
    options = {"compressors": ["mixed_sections", "log_field_fold"]}
    if folded:
        options["representation"] = "folded"
        options["compressors"].extend(["json_minify", "json_field_fold"])

    def wire(value):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()

    assert len(case["appended"]) == 3
    for carry_prepared in (False, True):
        raw, history = [], []
        prefix = wire({**case["envelope"], "input": []})[:-2]
        for turn, additions in enumerate(case["appended"]):
            raw.extend(additions)
            original = wire({**case["envelope"], "input": raw})
            request = {**case["envelope"], "input": history + additions if carry_prepared else list(raw)}
            before = wire(request)
            if not carry_prepared and kind == "search":
                assert wire(tokenfold.prepare_request(request, protocol="openai_responses").output) == original
            result = tokenfold.prepare_request(request, protocol="openai_responses", **options)
            assert wire(request) == before
            output = wire(result.output)
            assert output.startswith(prefix) and output.endswith(b"]}")
            prefix = output[:-2]
            history = result.output["input"]
            restored = json.loads(output)
            changed = {}
            for i, item in enumerate(restored["input"]):
                if item["type"] == "function_call_output":
                    frame = item["output"]
                    assert len(frame.encode()) < len(raw[i]["output"].encode())
                    if frame != request["input"][i]["output"]:
                        changed[f"/input/{i}/output"] = sha256(wire(frame)).hexdigest()
                    item["output"] = tokenfold.restore(frame)
                    if kind == "structured":
                        assert wire(json.loads(item["output"])) == wire(json.loads(raw[i]["output"]))
                        item["output"] = raw[i]["output"]
            assert wire(restored) == original
            assert len(changed) == (int(turn > 0) if carry_prepared else turn)
            units = [u for u in result.receipt.get("units", []) if u["sha256_before"] != u["sha256_after"]]
            proof = "json_roundtrip" if kind == "structured" else "text_roundtrip"
            assert all(u["lossless_proof"] == proof for u in units)
            assert {u["path"]: u["sha256_after"] for u in units} == changed


def test_fixed_columns_require_opt_in_and_restore_ordered_json():
    rows = [{"region": "north-east", "id": i, "ready": True} for i in range(36)]
    text = json.dumps(rows, separators=(",", ":"))
    request = {"model": "gpt-4o", "input": [
        {"type": "function_call", "call_id": "c1", "name": "list_routes", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1", "output": text},
    ]}
    base = ["mixed_sections", "log_field_fold", "json_minify", "json_field_fold"]
    for extra in ([], ["json_fixed_columns"]):
        prepared = tokenfold.prepare_request(
            request, protocol="openai_responses", representation="folded", compressors=base + extra
        )
        output = prepared.output["input"][1]["output"]
        assert ("all_rows_v1" in output) == bool(extra)
        assert tokenfold.restore(output) == text


def test_restore_published_0_6_2_sdk_fold():
    from hashlib import sha256

    fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-fit/core.json"
    legacy = json.loads(fixture.read_bytes())
    payload = legacy["proposal_payload"]
    # Published Python and Node 0.6.2 produced these same bytes.
    assert sha256(payload.encode()).hexdigest() == "db5646dd91d290a11085e3502d174fcd9b8549b61bfa12f31f59dbb2e91b5463"
    assert tokenfold.restore(payload) == legacy["original_payload"]


def test_public_root_uses_the_staged_sdk():
    for name in ("prepare", "prepare_request", "restore", "retrieve_tool", "stats", "wrap", "Tokenfold"):
        assert callable(getattr(tokenfold, name)), name
    for name in ("fit", "Data", "Context", "Receipt", "EncodingCounter", "InstallationError"):
        assert not hasattr(tokenfold, name), name
    from tokenfold import lowlevel
    assert lowlevel.detect(b"\x00\xff") == "binary"
    assert not hasattr(lowlevel, "compress")
    assert tokenfold.prepare({"answer": 42}).output == '{"answer":42}'


def test_native_prepare_uses_the_shared_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare"
    fixtures = [fixture for name in ("lossless.json", "modes.json", "requests.json", "gemini.json")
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


def test_private_custom_count_transcripts():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/counter.json"
    for fixture in json.loads(path.read_text(encoding="utf-8")):
        session = _native._sdk_begin_prepare(json.dumps(fixture["call"]), fixture["counter_id"], fixture["request"])
        action = json.loads(session.action())
        for index, expected in enumerate(fixture["actions"], 1):
            assert action == dict(action="count", candidate_id=index, counter_id=fixture["counter_id"],
                                  purpose=expected["purpose"], scope=fixture["scope"], payload=expected["payload"])
            action = json.loads(session.step(json.dumps(dict(candidate_id=index, counter_id=fixture["counter_id"],
                                                           tokens=expected["tokens"], basis="exact"))))
        assert action == {"action": "done"}
        reply = json.loads(session.finish())
        assert {key: reply[key] for key in fixture["expected"]} == fixture["expected"]
        assert reply["receipt"]["sdk_accounting"]["counter_id"] == fixture["counter_id"]
        assert reply["receipt"]["budget"] is None


def test_native_restore_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/restore.json"
    for fixture in json.loads(path.read_text(encoding="utf-8")):
        actual = json.loads(_native._sdk_restore_json(json.dumps(fixture["call"])))
        assert actual == fixture["expected"], fixture["name"]


def test_private_restore_refuses_oversized_expansion_without_output():
    wire = json.dumps({"text": '__tf_logfold1__\n["' + "a" * 1024 + '"]' + "\n0" * 8193})
    actual = json.loads(_native._sdk_restore_json(wire))
    assert set(actual) == {"error"}
    assert actual["error"]["code"] == "too_large"
    assert actual["error"]["class"] == "refused_error"


def test_public_and_native_retrieval_tool_definitions_match_wire_fixtures():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/retrieval-tools.json"
    for fixture in json.loads(path.read_text(encoding="utf-8")):
        definition = _native._sdk_retrieve_tool_json(fixture["protocol"])
        assert (json.loads(definition) if definition is not None else None) == fixture["expected"]
        if definition is not None:
            assert tokenfold.retrieve_tool(fixture["protocol"]) == fixture["expected"]


def test_composed_native_client_counts_stepped_results_and_closes():
    client = _native._SdkClient('{"defaults":{"mode":"observe"}}')
    wire = json.dumps({"input": {"kind": "text", "text": "{ \"a\" : 1 }"}})
    assert json.loads(client.prepare_json(wire))["mode"] == "observe"
    session = client.begin_prepare(wire, "test", False)
    for candidate_id, tokens in enumerate((10, 6), 1):
        session.step(json.dumps({"candidate_id": candidate_id, "counter_id": "test",
                                 "tokens": tokens, "basis": "exact"}))
    assert json.loads(session.finish())["would_save"] == 4
    totals = json.loads(client.stats_json())
    assert totals["calls"] == 2
    assert totals["saved"] == 0
    assert totals["would_save"] >= 4
    client.close()
    assert json.loads(client.prepare_json(wire))["error"]["code"] == "closed"
    assert json.loads(client.stats_json()) == totals


def test_private_reversible_prepare_publishes_restorable_markers(tmp_path):
    original = json.dumps({"rows": [{"id": (1 << 64) - 1 - i,
                                    "detail": "Keep the entire original record. " * 24}
                                   for i in range(20)]}, separators=(",", ":"))
    store = dict(namespace="sdk", data_dir=str(tmp_path))
    call = dict(input=dict(kind="text", text=original), store=store,
                options=dict(fidelity="reversible", policy=dict(keep_ratio=0.4)))
    decision = json.loads(_native._sdk_prepare_json(json.dumps(call)))
    assert decision["receipt"]["retrieval"]["marker_count"] > 1
    assert json.loads(_native._sdk_restore_json(json.dumps(
        dict(text=decision["output"], store=store)))) == {"output": original}

    request = json.dumps({
        "model": "gpt-4o-2024-08-06",
        "messages": [
            {"role": "assistant", "tool_calls": [{"id": "result-1", "type": "function",
                                                "function": {"name": "queue", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "result-1", "content": original},
        ],
        "tools": [json.loads(_native._sdk_retrieve_tool_json("openai_chat"))],
    })
    store = dict(store, data_dir=str(tmp_path / "request"))
    restore_client = _native._SdkClient(json.dumps(
        dict(store=True, **store, defaults=dict(call["options"], format="json"))))
    other = _native._SdkClient("{}")
    provider_call = dict(protocol="openai_chat", request=request, store=store,
                         options=call["options"])
    provider_decision = json.loads(restore_client.prepare_request_json(json.dumps(
        dict(protocol="openai_chat", request=request))))
    assert provider_decision["receipt"]["retrieval"]["marker_count"] > 1
    marked = json.loads(provider_decision["output"])["messages"][1]["content"]
    assert provider_decision["output"] == request.replace(json.dumps(original), json.dumps(marked), 1)
    assert json.loads(_native._sdk_restore_json(json.dumps(
        dict(text=marked, store=store)))) == {"output": original}
    marked_rows = json.loads(marked)["rows"]
    index, row = next((i, row) for i, row in enumerate(marked_rows) if "$tf_ref" in row)
    call = dict(ref=json.dumps(row["$tf_ref"]), query="record")
    retrieved = json.loads(restore_client.restore_json(json.dumps(
        dict(text=call["ref"], query=call["query"]))))["output"]
    assert retrieved == json.dumps(json.loads(original)["rows"][index], separators=(",", ":"))
    miss = json.loads(restore_client.restore_json(json.dumps(
        dict(text=call["ref"], query="nonmatching"))))
    assert miss["error"]["code"] == "not_found"
    stats = json.loads(restore_client.stats_json())
    assert stats["calls"] == 1 and stats["changed"] == 1
    assert stats["retrieval"] == {"hit": 1, "miss": 1, "expired": 0}
    assert json.loads(other.stats_json())["retrieval"] == {"hit": 0, "miss": 0, "expired": 0}
    body = json.loads(provider_decision["output"])
    tool = body["tools"][0]["function"]["name"]
    body["messages"] += [
        {"role": "assistant", "tool_calls": [{"id": "retrieve-1", "type": "function",
                                            "function": {"name": tool, "arguments": json.dumps(call)}}]},
        {"role": "tool", "tool_call_id": "retrieve-1", "content": retrieved},
    ]
    provider_call["request"] = json.dumps(body)
    follow_up = json.loads(_native._sdk_prepare_request_json(json.dumps(provider_call)))
    assert follow_up["output"] == provider_call["request"]
    assert follow_up["receipt"]["units"][-1]["skip_reason"] == "retrieve_loop_guard"

    body["messages"][-2]["tool_calls"][0]["function"]["name"] = "queue"
    provider_call["request"] = json.dumps(body)
    by_hash = json.loads(_native._sdk_prepare_request_json(json.dumps(provider_call)))
    assert by_hash["output"] == provider_call["request"]
    assert by_hash["receipt"]["units"][-1]["skip_reason"] == "stored_original"


def test_typed_gemini_preparation_matches_compact_native_wire():
    fixture_path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/gemini.json"
    [fixture] = json.loads(fixture_path.read_text(encoding="utf-8"))
    body = json.loads(fixture["call"]["request"])
    decision = tokenfold.prepare_request(body, protocol="gemini_generate", mode="observe")
    assert decision.output is body
    assert not decision.changed
    assert not decision.exact
    assert decision.would_save == 0
    assert decision.receipt["output_encoding"] == "json"

    wire = json.dumps({"protocol": "gemini_generate", "request": json.dumps(body, separators=(",", ":")),
                       "options": {"mode": "observe"}})
    serialized = json.loads(_native._sdk_prepare_request_json(wire))
    for key in ("tokens_before", "tokens_after", "would_save", "changed", "exact", "mode"):
        assert getattr(decision, key) == serialized[key]
    assert json.loads(serialized["output"]) == body


def test_public_raw_gemini_keeps_exact_wire_and_does_not_rewrite_twice():
    fixture_path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/gemini.json"
    [fixture] = json.loads(fixture_path.read_text(encoding="utf-8"))
    original = " \n" + fixture["call"]["request"] + "\n "
    exact = " \n" + fixture["expected"]["output"] + "\n "
    edited = tokenfold.prepare_request_json(original, protocol="gemini_generate")
    assert edited.output == exact
    protected = tokenfold.prepare_request_json(original, protocol="gemini_generate", protect=lambda _: True)
    assert not protected.changed and protected.output == original
    assert tokenfold.prepare_request_json(original, protocol="gemini_generate", protect=lambda _: False).output == exact
    assert edited.changed
    assert not edited.exact
    assert edited.receipt["output_encoding"] == "json"
    client = tokenfold.Tokenfold(fidelity="lossy", allow_unrecoverable=True, representation="folded")
    assert client.prepare_request_json(original, protocol="gemini_generate").output == exact
    again = client.prepare_request_json(edited.output, protocol="gemini_generate")
    assert again.output == exact
    assert not again.changed
    observed = client.prepare_request_json(original, protocol="gemini_generate", mode="observe")
    assert observed.output == original
    assert observed.would_save > 0
    assert client.prepare_request_json(original, protocol="gemini_generate", mode="passthrough").output == original
    frozen = client.prepare_request_json(original, protocol="gemini_generate", policy={"frozen_prefix_messages": 2})
    assert frozen.output == original
    seen = []
    tokenfold.prepare_request_json(original, protocol="gemini_generate", on_receipt=seen.append)
    assert len(seen) == 1


def test_public_raw_gemini_rejects_malformed_and_unsupported_input():
    for body in ("{", "[]", '{ "contents":[],"contents":[] }', "\ud800", b"{}"):
        with pytest.raises(tokenfold.InputError) as bad:
            tokenfold.prepare_request_json(body, protocol="gemini_generate")
        assert bad.value.code == "not_json"
    secret = "fixture-credential-must-not-echo"
    with pytest.raises(tokenfold.InputError) as malformed:
        tokenfold.prepare_request_json('{"contents":[],"secret":"' + secret + '"', protocol="gemini_generate")
    assert malformed.value.code == "not_json"
    assert malformed.value.receipt is None
    assert secret not in str(malformed.value)
    for options in ({"protocol": "openai_chat"}, {"protocol": "gemini_generate", "fidelity": "lossy"},
                    {"protocol": "gemini_generate", "policy": {"compress_system": True}}):
        with pytest.raises(tokenfold.InputError) as bad:
            tokenfold.prepare_request_json('{"contents":[]}', **options)
        assert bad.value.code == "bad_option"
    with pytest.raises(tokenfold.RefusedError) as large:
        tokenfold.prepare_request_json("é" * (4 * 1024 * 1024 + 1), protocol="gemini_generate")
    assert large.value.code == "too_large"
