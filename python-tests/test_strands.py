"""Exercise Strands dispatch and model delegation without configuring a provider."""

import asyncio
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


def test_model_replays_stable_tool_history_without_recounting_or_mutation():
    receipts = []
    inner = RecordingModel()
    model = TokenfoldModel(inner, on_receipt=receipts.append)
    history = [
        {"role": "assistant", "content": [{"toolUse": CALL}]},
        {"role": "user", "content": [{"toolResult": RESULT}]},
    ]
    model.stream(history)
    first = inner.request[0]
    assert first != history and len(receipts) == 1

    history.extend([
        {"role": "assistant", "content": [{"toolUse": dict(CALL, toolUseId="next")}]},
        {"role": "user", "content": [{"toolResult": dict(RESULT, toolUseId="next")}]},
    ])
    model.stream(history)
    second = inner.request[0]
    assert second[:2] == first and second[-1] != history[-1]
    assert len(receipts) == 2

    history.append({"role": "assistant", "content": [{"text": "done"}]})
    history.append({"role": "user", "content": [{"text": TEXT}]})
    model.structured_output(dict, history)
    prepared = inner.request[0]
    assert prepared[:-2] == second and prepared[-1] is history[-1]
    assert len(receipts) == 2
    for index in (1, 3):
        assert history[index]["content"][0]["toolResult"]["content"][0]["text"] == TEXT


@pytest.mark.parametrize(("calls", "results"), [
    ([{"toolUse": None}], [{"toolResult": RESULT}]),
    ([{"toolUse": CALL}], [{"toolResult": None}]),
    ([{"toolUse": CALL}] * 2, [{"toolResult": RESULT}] * 2),
    ([{"toolUse": CALL}, {"toolUse": dict(CALL, toolUseId="next")}], [{"toolResult": RESULT}] * 2),
    ([{"toolUse": CALL}], [{"toolResult": dict(RESULT, toolUseId="other")}]),
    ([{"toolUse": CALL, "text": "mixed"}], [{"toolResult": RESULT}]),
    ([{"toolUse": CALL}, {"cachePoint": {"type": "default"}}], [{"toolResult": RESULT}]),
])
def test_model_skips_ambiguous_pairs(calls, results):
    history = [{"role": "assistant", "content": calls}, {"role": "user", "content": results}]
    inner = RecordingModel()
    receipts = []
    TokenfoldModel(inner, on_receipt=receipts.append).stream(history)
    assert inner.request[0] is history and not receipts


def test_model_refuses_sensitive_historical_result_before_dispatch():
    inner = RecordingModel()
    sensitive = json.dumps({"key": "sk-" + "a" * 42}, indent=4)
    history = [
        {"role": "assistant", "content": [{"toolUse": CALL}]},
        {"role": "user", "content": [{"toolResult": dict(RESULT, content=[{"text": sensitive}])}]},
        {"role": "assistant", "content": [{"text": "done"}]},
        {"role": "user", "content": [{"text": "continue"}]},
    ]
    with pytest.raises(ValueError, match="Sensitive tool result refused"):
        TokenfoldModel(inner).stream(history)
    assert not hasattr(inner, "request")


@pytest.mark.parametrize("name", ["retrieve", "tokenfold_retrieve", "mcp__tokenfold__tokenfold_retrieve"])
def test_model_never_recompresses_retrieved_history(name):
    inner = RecordingModel()
    receipts = []
    model = TokenfoldModel(inner, on_receipt=receipts.append)
    history = [
        {"role": "assistant", "content": [{"toolUse": dict(CALL, name=name)}]},
        {"role": "user", "content": [{"toolResult": RESULT}]},
    ]
    model.stream(history)
    assert inner.request[0] is history and not receipts
    history.append({"role": "user", "content": [{"text": "continue"}]})
    model.stream(history)
    assert inner.request[0] is history and not receipts


def test_count_and_requested_summary_use_the_same_outbound_history_without_receipts():
    class ContextModel(RecordingModel):
        async def count_tokens(self, messages, **kwargs):
            self.request = messages, kwargs
            return 123

        async def summarize(self, messages, **kwargs):
            self.request = messages, kwargs
            return self.handle

    inner = ContextModel()
    receipts = []
    model = TokenfoldModel(inner, on_receipt=receipts.append)
    history = [
        {"role": "assistant", "content": [{"toolUse": CALL}]},
        {"role": "user", "content": [{"toolResult": RESULT}]},
    ]
    model.stream(history)
    prepared = inner.request[0]
    assert prepared != history
    assert asyncio.run(model.count_tokens(messages=history, system_prompt="count")) == 123
    assert inner.request == (prepared, {"system_prompt": "count"})
    assert asyncio.run(model.summarize(history, instructions="short")) is inner.handle
    assert inner.request == (prepared, {"instructions": "short"})
    assert len(receipts) == 1 and history[-1]["content"][0]["toolResult"] is RESULT
