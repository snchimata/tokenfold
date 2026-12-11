import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from tokenfold import _native


class TestSdkWrapperWire(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        _native.count("encoding", "o200k_base", "text", "rendered_text", '"prewarm"')

    def test_wrapper_binding_returns_patches_and_not_the_request(self):
        fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/requests.json"
        client = _native._SdkClient("{}")
        options = {"policy": {"deadline_ms": 3000}}
        self.assertEqual(json.loads(client.validate_wrapper_options_json(
            json.dumps({"options": options}))), {"valid": True})
        path_by_protocol = {
            "openai_chat": "/messages/2/content",
            "anthropic_messages": "/messages/1/content/0/content/0/text",
            "openai_responses": "/input/2/output/0/text",
        }
        cases = json.loads(fixture.read_bytes())
        for case in cases:
            call = dict(case["call"], options=options)
            with self.subTest(case=case["name"]):
                reply = json.loads(client.prepare_wrapper_json(json.dumps(call)))
                self.assertNotIn("output", reply)
                self.assertEqual(reply["patches"], [
                    {"path": path_by_protocol[call["protocol"]], "text": '{"rows":[1,2,3,4,5]}'},
                ])
                self.assertEqual(reply["receipt"]["sdk_accounting"]["counter_id"], "tokenfold:wrapper-skeleton")
        self.assertEqual(json.loads(client.stats_json())["changed"], len(cases))

    def test_wrapper_binding_rejects_hard_budget_and_closed_client(self):
        client = _native._SdkClient("{}")
        invalid = client.validate_wrapper_options_json('{"options":{"require_target":true}}')
        self.assertEqual(json.loads(invalid)["error"]["code"], "bad_option")
        client.close()
        closed = client.validate_wrapper_options_json("{}")
        self.assertEqual(json.loads(closed)["error"]["code"], "closed")

    def test_wrapper_zero_deadline_does_not_count_or_release_a_patch(self):
        fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/requests.json"
        call = json.loads(fixture.read_bytes())[0]["call"]
        call["options"] = {"policy": {"deadline_ms": 0}}
        native = _native._SdkClient("{}")
        reply = json.loads(native.prepare_wrapper_json(json.dumps(call)))
        self.assertEqual((reply["reason"], reply["patches"]), ("deadline", []))
        self.assertEqual(reply["receipt"]["sdk_accounting"]["original"], {"basis": "unavailable", "tokens": None})

    def test_wrapper_only_returns_reversible_patches_after_store_publication(self):
        with TemporaryDirectory() as tmp:
            blocked = Path(tmp) / "blocked"
            blocked.write_text("this is not a directory", encoding="utf-8")
            # Commas give the bounded tokenizer exact cuts inside the large strings.
            source = json.dumps({"rows": [
                {"id": i, "detail": "original record, " * 42} for i in range(20)
            ]}, separators=(",", ":"))
            request = {
                "model": "gpt-4o",
                "tools": [json.loads(_native._sdk_retrieve_tool_json("openai_chat"))],
                "messages": [
                    {"role": "assistant", "tool_calls": [{"id": "call-1", "type": "function",
                        "function": {"name": "lookup", "arguments": "{}"}}]},
                    {"role": "tool", "tool_call_id": "call-1", "content": source},
                ],
            }
            call = json.dumps({"protocol": "openai_chat", "request": json.dumps(request), "options": {
                "fidelity": "reversible", "policy": {"keep_ratio": 0.4, "deadline_ms": 3000},
            }})
            blocked_client = _native._SdkClient(json.dumps({"store": True, "data_dir": str(blocked)}))
            refused = json.loads(blocked_client.prepare_wrapper_json(call))
            self.assertEqual((refused["patches"], refused["reason"]), ([], "store_unavailable"))
            accepted = _native._SdkClient(json.dumps({"store": True, "data_dir": tmp}))
            [edit] = json.loads(accepted.prepare_wrapper_json(call))["patches"]
            self.assertEqual(edit["path"], "/messages/1/content")
            self.assertIn("$tf_ref", edit["text"])
            restored = json.loads(accepted.restore_json(json.dumps({"text": edit["text"]})))
            self.assertEqual(restored["output"], source)
