"""Exercise Strands dispatch and model delegation without configuring a provider."""

import json

import pytest

pytest.importorskip("strands")
from strands.hooks import AfterToolCallEvent, HookRegistry
from strands.models import Model

from tokenfold.integrations.strands import TokenfoldHookProvider, TokenfoldModel


TEXT = json.dumps({"note": "a  b", "items": list(range(50))}, indent=4)
CALL = {"toolUseId": "id", "name": "lookup", "input": {}}
RESULT = {"toolUseId": "id", "status": "success", "content": [{"text": TEXT}]}


def test_hook_prepares_only_successful_unprotected_results():
    receipts = []
    registry = HookRegistry()
    registry.add_hook(TokenfoldHookProvider(on_receipt=receipts.append))

    def dispatch(call, result, **options):
        event = AfterToolCallEvent(agent=object(), selected_tool=None, invocation_state={},
                                   tool_use=call, result=result, **options)
        registry.invoke_callbacks(event)
        return event.result

    for call, result, options in [
        (CALL, dict(RESULT, status="error"), {}),
        (CALL, RESULT, {"exception": RuntimeError()}),
        (CALL, RESULT, {"cancel_message": "stopped"}),
        (CALL, RESULT, {"retry": True}),
        (dict(CALL, name="Read"), RESULT, {}),
        (dict(CALL, reasoningSignature="signed"), RESULT, {}),
        (CALL, dict(RESULT, toolUseId="other"), {}),
        (CALL, dict(RESULT, content=[{"json": {"items": [1]}}]), {}),
        (CALL, dict(RESULT, content=[{"text": TEXT, "offloaded": {}}]), {}),
    ]:
        assert dispatch(call, result, **options) is result

    prepared = dispatch(CALL, RESULT)
    assert prepared["toolUseId"] == "id" and prepared["status"] == "success"
    output = prepared["content"][0]["text"]
    assert len(output) < len(TEXT) and json.loads(output) == json.loads(TEXT)
    assert RESULT["content"][0]["text"] == TEXT
    assert len(receipts) == 1 and receipts[0].output == ""


class RecordingModel(Model):
    def __init__(self):
        self.config = {}
        self.handle = object()

    def update_config(self, **options):
        self.config.update(options)

    def get_config(self):
        return self.config

    def stream(self, messages, **kwargs):
        self.request = messages, kwargs
        return self.handle

    def structured_output(self, output_model, prompt, **kwargs):
        self.request = prompt, kwargs
        return self.handle


def test_model_keeps_history_and_native_handles():
    inner = RecordingModel()
    model = TokenfoldModel(inner)
    model.update_config(model_id="local")
    assert model.get_config() == {"model_id": "local"}
    error = {"toolResult": dict(RESULT, toolUseId="error", status="error")}
    messages = [
        {"role": "user", "content": [{"text": TEXT}]},
        {"role": "assistant", "content": [{"toolUse": CALL}, {"toolUse": dict(CALL, toolUseId="error")}]},
        {"role": "user", "content": [{"toolResult": RESULT}, error]},
    ]
    assert model.stream(messages, system_prompt="local") is inner.handle
    prepared, options = inner.request
    assert options == {"system_prompt": "local"}
    assert prepared[0] is messages[0] and prepared[1] is messages[1]
    assert prepared[-1]["content"][1] is error
    output = prepared[-1]["content"][0]["toolResult"]["content"][0]["text"]
    assert len(output) < len(TEXT) and json.loads(output) == json.loads(TEXT)
    assert messages[-1]["content"][0]["toolResult"]["content"][0]["text"] == TEXT
    assert model.structured_output(dict, messages) is inner.handle
    assert inner.request[0] == prepared
    messages[-1]["content"].append({"cachePoint": {"type": "default"}})
    model.stream(messages)
    assert inner.request[0] is messages
