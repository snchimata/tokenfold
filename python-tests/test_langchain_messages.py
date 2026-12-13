import json

import pytest

pytest.importorskip("langchain_core")
from langchain_core.messages import ToolMessage, ToolMessageChunk
from tokenfold.integrations.langchain import prepare_tool_messages, prepare_tool_result


def test_preparation_preserves_artifacts_and_protected_results():
    text = json.dumps({"key": "a   b", "items": list(range(50))}, indent=4)
    msg = ToolMessage(content=text, artifact=object(), tool_call_id="x")
    protected = [
        msg.model_copy(update={"name": "Read"}),
        msg.model_copy(update={"status": "error"}),
        msg.model_copy(update={"additional_kwargs": {"signature": "s"}}),
        ToolMessageChunk(content=text, tool_call_id="x"),
    ]
    receipts = []
    result, *others = prepare_tool_messages([msg, *protected], on_receipt=receipts.append)
    assert all(a is b for a, b in zip(protected, others, strict=True))
    assert msg.content == text and len(result.content) < len(text)
    assert result.artifact is msg.artifact and result.id == msg.id
    assert json.loads(result.content) == json.loads(text)
    assert len(receipts) == 1 and receipts[0].output == "" and receipts[0].saved > 0


def test_no_adoption_or_callback_on_invalid_ambiguous_or_sensitive_input():
    receipts = []
    for text in ("plain", "{", '{"a": NaN}', '{"a":1,"a":2}', "[]"):
        assert prepare_tool_result(text, on_receipt=receipts.append) == text
    with pytest.raises(ValueError, match="Sensitive tool result refused"):
        prepare_tool_result(json.dumps({"key": "sk-" + "a" * 42}, indent=4), on_receipt=receipts.append)
    assert not receipts
