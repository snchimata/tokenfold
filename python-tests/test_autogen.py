import asyncio
import json

import pytest

pytest.importorskip("autogen_core")
from autogen_core import CancellationToken
from autogen_core.tools import FunctionTool

from tokenfold.integrations.autogen import prepare_tools


def test_function_tool_preserves_schema_token_and_original():
    text = json.dumps({"rows": list(range(60))}, indent=4)
    calls = []

    async def search(query: str, cancellation_token: CancellationToken) -> str:
        calls.append((query, cancellation_token))
        return text

    original = FunctionTool(search, description="Local lookup", strict=True)
    receipts = []
    wrapped, = prepare_tools([original], on_receipt=receipts.append)
    assert wrapped is not original
    assert wrapped.schema == original.schema
    assert wrapped.args_type() is original.args_type()
    assert wrapped.return_type() is str
    assert prepare_tools([wrapped])[0] is wrapped

    token = CancellationToken()
    result = asyncio.run(wrapped.run_json({"query": "q"}, token, call_id="abc"))
    assert calls == [("q", token)]
    assert len(result) < len(text) and json.loads(result) == json.loads(text)
    assert wrapped.return_value_as_string(result) == result
    assert len(receipts) == 1 and receipts[0].output == "" and receipts[0].saved > 0
    assert asyncio.run(original.run_json({"query": "q"}, token)) == text


def test_sync_tools_preserve_objects_exceptions_and_protected_tools():
    payload = {"rows": list(range(30))}
    error = RuntimeError("tool failed")

    def lookup(fail: bool) -> dict:
        if fail:
            raise error
        return payload

    original = FunctionTool(lookup, description="Local lookup")
    protected = FunctionTool(lookup, description="Read file", name="Read")
    other = object()
    receipts = []
    wrapped, read, untouched = prepare_tools([original, protected, other], on_receipt=receipts.append)
    assert read is protected and untouched is other
    assert asyncio.run(wrapped.run_json({"fail": False}, CancellationToken())) is payload
    with pytest.raises(RuntimeError) as exc:
        asyncio.run(wrapped.run_json({"fail": True}, CancellationToken()))
    assert exc.value is error
    assert not receipts
