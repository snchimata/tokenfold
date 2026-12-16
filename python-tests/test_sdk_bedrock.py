import hashlib
import importlib.util
import json
import os
from dataclasses import dataclass
import unittest
from unittest.mock import patch

import tokenfold as tf
from tokenfold.integrations.bedrock import prepare_converse


VALUE = {"records": [{"id": i, "label": "fixture"} for i in range(15)]}
PRETTY = json.dumps(VALUE, indent=4)
COMPACT = json.dumps(VALUE, separators=(",", ":"))


def use(identifier):
    return {"toolUse": {"toolUseId": identifier, "name": "lookup", "input": {"id": 7}}}


def result(identifier, text=PRETTY):
    return {"toolResult": {"toolUseId": identifier, "content": [{"text": text}]}}


def request():
    return {"modelId": "fixture-model", "messages": [
        {"role": "user", "content": [{"text": "Please look up the fixture."}]},
        {"role": "assistant", "content": [use("previous")]},
        {"role": "user", "content": [result("previous")]},
        {"role": "assistant", "content": [use("latest")]},
        {"role": "user", "content": [result("latest")]},
    ]}


@dataclass
class LocalConverseStub:
    # This is a fake, local checkpoint proving preparation precedes the caller's signer.
    received: dict | None = None

    def converse(self, **params):
        self.received = params
        return hashlib.sha256(json.dumps(params, separators=(",", ":")).encode()).hexdigest()


class TestBedrockPreparation(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tf.Tokenfold() as client:
            client.prepare(PRETTY, format="json")

    def test_compacts_latest_linked_text_before_the_caller_signs(self):
        native = LocalConverseStub()
        params = request()
        original_messages = params["messages"]
        old = original_messages[-3]["content"][0]["toolResult"]["content"][0]
        latest = original_messages[-1]["content"][0]["toolResult"]["content"][0]
        default_calls = tf.stats().calls
        prepared = prepare_converse(params)
        self.assertIsNot(prepared, params)
        self.assertLess(len(COMPACT), len(PRETTY))
        leaf = prepared["messages"][-1]["content"][0]["toolResult"]["content"][0]
        self.assertEqual(leaf["text"], COMPACT)
        self.assertEqual(json.loads(leaf["text"]), VALUE)
        self.assertEqual(latest["text"], PRETTY)
        self.assertEqual(old["text"], PRETTY)
        for before, after in zip(original_messages[:-1], prepared["messages"][:-1]):
            self.assertIs(before, after)
        expected = hashlib.sha256(json.dumps(prepared, separators=(",", ":")).encode()).hexdigest()
        self.assertEqual(native.converse(**prepared), expected)
        self.assertIs(native.received["messages"], prepared["messages"])
        self.assertEqual(tf.stats().calls, default_calls)

    def test_preserves_opaque_provider_options_and_historical_media_by_identity(self):
        params = request()
        guard = {"image": {"source": {"bytes": b"fixture"}}}
        params["messages"][0]["content"].append(guard)
        config = {"toolChoice": {"auto": {}}}
        params["toolConfig"] = config
        prepared = prepare_converse(params)
        self.assertIsNot(params, prepared)
        self.assertIs(prepared["toolConfig"], config)
        self.assertIs(prepared["messages"][0]["content"][1], guard)

    def test_ambiguous_or_protected_history_is_byte_for_byte_passthrough(self):
        for scenario in ["signed", "cache", "system-cache", "catalog-cache", "orphan", "duplicate", "history-id-reuse",
                         "server-tool", "failed", "mixed-json", "bad-union", "plain-text", "already-compact", "guardrail"]:
            with self.subTest(scenario=scenario):
                params = request()
                messages = params["messages"]
                latest = messages[-1]["content"]
                call = messages[-2]["content"][0]["toolUse"]
                value = latest[0]["toolResult"]
                if scenario == "signed":
                    messages[1]["content"].append({"reasoningContent": {"reasoningText": {"text": "opaque", "signature": "fixture-signature"}}})
                elif scenario == "cache":
                    messages[0]["content"].append({"cachePoint": {"type": "default"}})
                elif scenario == "system-cache":
                    params["system"] = [{"cachePoint": {"type": "default"}}]
                elif scenario == "catalog-cache":
                    params["toolConfig"] = {"tools": [{"cachePoint": {"type": "default"}}]}
                elif scenario == "orphan":
                    value["toolUseId"] = "unmatched"
                elif scenario == "duplicate":
                    latest.append(result("latest"))
                elif scenario == "history-id-reuse":
                    messages[1]["content"][0]["toolUse"]["toolUseId"] = "latest"
                elif scenario == "server-tool":
                    call["type"] = "server_tool_use"
                elif scenario == "failed":
                    value["status"] = "error"
                elif scenario == "mixed-json":
                    value["content"].append({"json": {"already": "structured"}})
                elif scenario == "bad-union":
                    value["content"][0]["json"] = {"competing": "tag"}
                elif scenario == "plain-text":
                    value["content"][0]["text"] = "Not an embedded JSON value."
                elif scenario == "already-compact":
                    value["content"][0]["text"] = COMPACT
                elif scenario == "guardrail":
                    params["guardrailConfig"] = {"guardrailIdentifier": "fixture", "guardrailVersion": "1"}
                self.assertIs(prepare_converse(params), params)

    def test_no_partial_mutation_on_core_redaction_or_over_limit(self):
        params = request()
        params["messages"][-2]["content"].append(use("second"))
        sensitive = json.dumps({"token": "ghp_" + "Ab3" * 12, "records": [1, 2]}, indent=4)
        params["messages"][-1]["content"].append(result("second", sensitive))
        self.assertIs(prepare_converse(params), params)
        wide = request()
        wide["messages"][-1]["content"][0]["toolResult"]["content"][0]["text"] = PRETTY * 128
        self.assertIs(prepare_converse(wide), wide)
        with patch.dict("os.environ", {"TOKENFOLD_SDK_OFF": "1"}):
            self.assertIs(prepare_converse(params), params)

    def test_rechecks_eligibility_if_the_request_changes_during_native_work(self):
        params = request()
        original = tf.Tokenfold.prepare

        def mutated(client, *args, **kwargs):
            prepared = original(client, *args, **kwargs)
            params["messages"][-1]["content"][0]["toolResult"]["toolUseId"] = "orphan"
            return prepared

        with patch.object(tf.Tokenfold, "prepare", mutated):
            self.assertIs(prepare_converse(params), params)
        self.assertEqual(params["messages"][-1]["content"][0]["toolResult"]["content"][0]["text"], PRETTY)

    @unittest.skipUnless(importlib.util.find_spec("botocore"), "optional cached Botocore serializer unavailable")
    def test_aws_serializer_accepts_the_prepared_kwargs_for_both_operations(self):
        from botocore.config import Config
        from botocore.httpsession import URLLib3Session
        from botocore.loaders import Loader
        from botocore.model import ServiceModel
        from botocore.serialize import create_serializer
        from botocore.session import Session

        class Signed(Exception):
            pass

        def capture(request, **kwargs):
            raise Signed(request)

        env = {k: v for k, v in os.environ.items() if not k.startswith("AWS_")}
        env.update(AWS_CONFIG_FILE=os.devnull, AWS_SHARED_CREDENTIALS_FILE=os.devnull,
                   AWS_EC2_METADATA_DISABLED="true")
        self.enterContext(patch.object(URLLib3Session, "send", side_effect=AssertionError("unexpected network")))
        with patch.dict(os.environ, env, clear=True):
            client = Session().create_client(
                "bedrock-runtime", region_name="us-east-1", endpoint_url="https://fixture.invalid",
                aws_access_key_id="synthetic", aws_secret_access_key="not-a-credential",
                config=Config(signature_version="v4", retries={"max_attempts": 0}),
            )
        self.addCleanup(client.close)
        client.meta.events.register("before-send.bedrock-runtime.*", capture)

        model = ServiceModel(Loader().load_service_model("bedrock-runtime", "service-2"))
        serializer = create_serializer(model.metadata["protocol"])
        prepared = prepare_converse(request())
        for name, path in [("Converse", "/converse"), ("ConverseStream", "/converse-stream")]:
            with self.subTest(operation=name):
                wire = serializer.serialize_to_request(prepared, model.operation_model(name))
                self.assertTrue(wire["url_path"].endswith(path))
                body = json.loads(wire["body"])
                self.assertEqual(body["messages"][-1]["content"][0]["toolResult"]["content"][0]["text"], COMPACT)
                self.assertEqual(body["messages"][2]["content"][0]["toolResult"]["content"][0]["text"], PRETTY)
                operation = client.converse if name == "Converse" else client.converse_stream
                with self.assertRaises(Signed) as intercepted:
                    operation(**prepared)
                signed = intercepted.exception.args[0]
                self.assertEqual(signed.url, "https://fixture.invalid/model/fixture-model" + path)
                self.assertEqual(signed.body, wire["body"])
                self.assertTrue(signed.headers["Authorization"].startswith(b"AWS4-HMAC-SHA256 Credential=synthetic/"))
