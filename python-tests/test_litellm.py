"""Offline LiteLLM callback contract against the installed SDK and shared golden."""

import asyncio
from copy import deepcopy
from importlib.util import find_spec
import json
from pathlib import Path

import pytest


@pytest.fixture
def callback(monkeypatch):
    if find_spec("litellm") is None:
        pytest.skip("install tokenfold[litellm]")
    monkeypatch.setenv("LITELLM_LOCAL_MODEL_COST_MAP", "True")
    monkeypatch.setenv("HF_HUB_OFFLINE", "1")
    from tokenfold.integrations.litellm import TokenfoldCallback
    return TokenfoldCallback


@pytest.fixture
def chat():
    path = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/requests.json"
    case = next(c for c in json.loads(path.read_text(encoding="utf8"))
                if c["name"] == "openai-chat-only-tool-result")
    return json.loads(case["call"]["request"]), json.loads(case["expected"]["output"])


def invoke(callback, data, kind="acompletion"):
    return asyncio.run(callback.async_pre_call_hook(user_api_key_dict=object(), cache=object(),
                                                     data=data, call_type=kind))


def test_hook_preserves_headers_stream_metadata_and_input(callback, chat):
    body, expected = chat
    original = deepcopy(body)
    opaque = object()
    data = dict(body, stream=True, metadata=opaque, litellm_logging_obj=opaque)
    receipts = []
    hook = callback(on_receipt=receipts.append)
    result = invoke(hook, data)
    assert result == {**data, "messages": expected["messages"]}
    assert result["messages"][0] is data["messages"][0]
    assert body == original
    assert invoke(hook, result, "completion") is result
    assert len(receipts) == 1 and receipts[0].output == "" and receipts[0].saved > 0


def test_bypass_ambiguous_protected_and_nonchat_requests(callback, chat, monkeypatch):
    body, _ = chat
    hook = callback()
    assert invoke(hook, body, "aresponses") is body
    cached = dict(body, prompt_cache_key="p")
    assert invoke(hook, cached) is cached
    for update in ({"tool_call_id": "wrong"}, {"status": "error"}, {"cache_control": {}},
                   {"content": [{"type": "text", "text": "hello"}]}, {"name": "Read"}):
        data = deepcopy(body)
        data["messages"][-1].update(update)
        assert invoke(hook, data) is data
    protected = deepcopy(body)
    protected["messages"][-2]["tool_calls"][0]["function"]["name"] = "Read"
    assert invoke(hook, protected) is protected
    monkeypatch.setenv("TOKENFOLD_SDK_OFF", "1")
    assert invoke(hook, body) is body


def test_tool_redaction_never_falls_back_to_original(callback, chat):
    body, _ = chat
    body["messages"][-1]["content"] = json.dumps({"key": "sk-" + "a" * 42}, indent=4)
    with pytest.raises(ValueError, match="Sensitive tool result refused"):
        invoke(callback(), body)
