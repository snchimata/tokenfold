"""Offline checks using Agno's real response loop and a local model."""

import asyncio
import json

import pytest

pytest.importorskip("agno")

from agno.models.base import Model
from agno.models.message import Message
from agno.models.response import ModelResponse

from tokenfold.integrations.agno import prepare_messages, wrap_model

PRETTY = json.dumps({"items": list(range(60))}, indent=4)


class LocalModel(Model):
    def invoke(self, messages, **kwargs):
        return ModelResponse(content=messages[-1].content)

    async def ainvoke(self, messages, **kwargs):
        return ModelResponse(content=messages[-1].content)

    def invoke_stream(self, messages, **kwargs):
        yield ModelResponse(content=messages[-1].content)

    async def ainvoke_stream(self, messages, **kwargs):
        yield ModelResponse(content=messages[-1].content)

    def _parse_provider_response(self, response, **kwargs):
        return response

    def _parse_provider_response_delta(self, response):
        return response


def test_agno_prepares_only_successful_plain_tool_messages():
    source = Message(role="tool", content=PRETTY, tool_name="lookup", tool_call_id="call")
    untouched = [
        source.model_copy(update=update) for update in (
            {"role": "system"}, {"role": "user"}, {"tool_call_error": True},
            {"content": [PRETTY]}, {"tool_name": "Read"}, {"name": "WRITE"},
            {"provider_data": {"signature": "signed"}}, {"compressed_content": "existing"},
            {"stop_after_tool_call": True},
        )
    ]
    receipts = []
    edited, *rest = prepare_messages([source, *untouched], on_receipt=receipts.append)
    assert all(old is new for old, new in zip(untouched, rest, strict=True))
    assert edited.id == source.id and edited.tool_call_id == "call"
    assert source.content == PRETTY and len(edited.content) < len(PRETTY)
    assert json.loads(edited.content) == json.loads(PRETTY)
    assert len(receipts) == 1 and receipts[0].saved > 0


def test_agno_response_loop_and_streams_use_prepared_views():
    original = LocalModel(id="fixture", provider="local")
    receipts = []
    wrapped = wrap_model(original, on_receipt=receipts.append)
    assert isinstance(wrapped, LocalModel)
    msg = Message(role="tool", content=PRETTY, tool_call_id="call")
    assert original.invoke([msg]).content == PRETTY

    async def run():
        yield (await wrapped.aresponse(messages=[msg])).content
        async for chunk in wrapped.ainvoke_stream(messages=[msg]):
            yield chunk.content

    async def collect():
        return [content async for content in run()]

    outputs = [wrapped.response(messages=[msg]).content, next(wrapped.invoke_stream([msg])).content]
    outputs.extend(asyncio.run(collect()))
    assert len(outputs) == len(receipts) == 4
    assert all(json.loads(text) == json.loads(PRETTY) and len(text) < len(PRETTY) for text in outputs)
    assert msg.content == PRETTY
    with pytest.raises(TypeError):
        wrap_model(wrapped)
