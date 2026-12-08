import json
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import tokenfold
from tokenfold import _sdk
from tokenfold._sdk import BudgetError, InputError, Tokenfold, UnavailableError, prepare


class TestSdkFacade(unittest.TestCase):
    def test_distinguishes_text_data_and_explicit_requests(self):
        self.assertFalse(hasattr(tokenfold, "prepare"))  # switched only at paired cutover
        source = '{ "rows" : [ 1, 2 ] }'
        self.assertEqual(prepare(source, mode="passthrough").output, source)
        data = {"messages": [{"role": "tool", "content": source}], "model": "business"}
        self.assertEqual(json.loads(prepare(data).output), data)

        metadata = {"kept": [True]}
        user = {"role": "user", "content": "keep  me"}
        assistant = {"role": "assistant", "content": None, "tool_calls": [
            {"id": "call-1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}]}
        tool = {"role": "tool", "tool_call_id": "call-1", "content": source}
        request = {"messages": [user, assistant, tool], "model": "gpt-4o", "metadata": metadata}
        with Tokenfold(mode="observe", format="text") as tf:
            observed = tf.prepare_request(request, protocol="openai_chat")
            self.assertIs(observed.output, request)
            application = tf.prepare_request(request, protocol="openai_chat", mode="optimize")
            self.assertTrue(application.changed)
            self.assertEqual(application.output["messages"][2]["content"], '{"rows":[1,2]}')
            self.assertIs(application.output["messages"][0], user)
            self.assertIs(application.output["messages"][1], assistant)
            self.assertIs(application.output["metadata"], metadata)
            self.assertEqual(tool["content"], source)
            self.assertEqual(application.receipt["schema_version"], "2.2")
            self.assertEqual(tf.stats().calls, 2)
        with self.assertRaises(UnavailableError) as refused:
            tf.prepare("closed")
        self.assertEqual(refused.exception.code, "closed")

    def test_refuses_non_json_and_preserves_native_error_codes(self):
        for invalid in [float("nan"), float("inf"), 2**53, set(), "\ud800"]:
            with self.subTest(type=type(invalid)), self.assertRaises(InputError) as refused:
                prepare({"invalid": invalid})
            self.assertEqual(refused.exception.code, "not_json")
            self.assertFalse(refused.exception.retryable)
        with self.assertRaises(InputError) as refused:
            prepare("x", require_target=True)
        self.assertEqual(refused.exception.code, "bad_option")
        with self.assertRaises(UnavailableError) as refused:
            Tokenfold(fidelity="reversible")
        self.assertEqual(refused.exception.code, "needs_store")

    def test_read_switch_on_every_call(self):
        with Tokenfold() as tf, patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}):
            source = '{ "rows" : [ 1, 2 ] }'
            decision = tf.prepare(source)
            self.assertEqual((decision.output, decision.reason), (source, "env_off"))

    def test_decision_display_and_required_budget_do_not_publish_content(self):
        source = "private fixture words " * 30
        with Tokenfold() as tf:
            d = tf.prepare(source, mode="passthrough")
            self.assertIn("local tokens", str(d))
            self.assertIn("passthrough", str(d))
            self.assertNotIn("private fixture", str(d))
            self.assertNotIn("private fixture", repr(d))
            with self.assertRaises(BudgetError) as refused:
                tf.prepare(source, target_tokens=1, require_target=True)
            self.assertEqual(refused.exception.code, "unmet")
            self.assertIsNotNone(refused.exception.receipt)
            self.assertFalse(hasattr(refused.exception, "output"))

    def test_retrieval_is_opt_in_and_counts_explicit_lookups(self):
        self.assertEqual(_sdk.restore("plain text"), "plain text")
        rows = [{"id": str(2**64 - 1 - i), "detail": "original record " * 42} for i in range(20)]
        source = json.dumps({"rows": rows}, separators=(",", ":"))
        with TemporaryDirectory() as directory, Tokenfold(
            store=True, namespace="facade", data_dir=directory, fidelity="reversible",
            policy={"keep_ratio": 0.4},
        ) as tf:
            tool = tf.retrieve_tool("openai_chat")
            self.assertEqual(tool["function"]["name"], _sdk.RETRIEVE_TOOL_NAME)
            assistant = {"role": "assistant", "tool_calls": [
                {"id": "call-1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}]}
            request = {"model": "gpt-4o", "messages": [
                assistant, {"role": "tool", "tool_call_id": "call-1", "content": source},
            ], "tools": [tool]}
            result = tf.prepare_request(request, protocol="openai_chat")
            self.assertIs(result.output["tools"], request["tools"])
            marked = json.loads(result.output["messages"][1]["content"])["rows"]
            index, row = next((i, row) for i, row in enumerate(marked) if "$tf_ref" in row)
            reference = json.dumps(row["$tf_ref"])
            self.assertEqual(json.loads(tf.restore(reference, query="record")), rows[index])
            with self.assertRaises(_sdk.MissingError) as refused:
                tf.restore(reference, query="nonmatching")
            self.assertEqual(refused.exception.code, "not_found")
            self.assertEqual(tf.stats().retrieval, {"hit": 1, "miss": 1, "expired": 0})
        with self.assertRaises(InputError) as refused:
            _sdk.retrieve_tool("unrecognized")
        self.assertEqual(refused.exception.code, "bad_option")
