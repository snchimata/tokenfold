"""Opt-in LangChain-to-provider routing check; all provider transport is in-memory."""

import json
from copy import deepcopy
from unittest import IsolatedAsyncioTestCase, TestCase

import anthropic
import httpx2
import openai
from langchain_anthropic import ChatAnthropic
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_openai import ChatOpenAI
from langsmith import tracing_context
from pydantic import BaseModel

from python_provider_wrap_check import BASE, CLAUDE_MESSAGE, KEY, ORIGINAL, PATCHED
from python_provider_wrap_probe import copy_and_patch

ANTHROPIC_BASE = BASE.removesuffix("/v1")


class Answer(BaseModel):
    ok: bool


def history():
    return [
        HumanMessage(content="Find the rows"),
        AIMessage(content="", tool_calls=[{"name": "lookup", "args": {}, "id": "toolu_fixture"}]),
        ToolMessage(content=ORIGINAL, tool_call_id="toolu_fixture"),
    ]


def tool_slot(protocol, items):
    if protocol == "openai_responses":
        return next(item for item in items if item["type"] == "function_call_output"), "output"
    if protocol == "openai_chat":
        return next(item for item in items if item["role"] == "tool"), "content"
    return next(block for block in items[-1]["content"] if block["type"] == "tool_result"), "content"


def fake_sdk_prepare(seen):
    def observe(protocol, args):
        seen.append((protocol, args.get("stream") is True))
        key = "input" if protocol == "openai_responses" else "messages"
        items = deepcopy(args[key])
        item, field = tool_slot(protocol, items)
        if item[field] != ORIGINAL:
            raise ValueError("unexpected fixture tool text")
        item[field] = PATCHED
        return {**args, key: items}

    return observe


def transport(sent):
    def reply(request):
        assert request.url.host == "provider.invalid"
        path = request.url.path.removeprefix("/v1/")
        body = json.loads(request.content)
        sent.append((path, body, request.headers.get("anthropic-beta"), request.headers.get("x-stainless-raw-response")))
        answer = '{"ok":true}'
        if path == "chat/completions":
            return httpx2.Response(
                200,
                json={
                    "id": "chat_fixture", "object": "chat.completion", "created": 1, "model": "gpt-4o",
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": answer}}],
                },
            )
        if path == "responses":
            return httpx2.Response(
                200,
                json={
                    "id": "resp_fixture", "object": "response", "model": "gpt-4o", "created_at": 1,
                    "output": [{"id": "msg_fixture", "type": "message", "status": "completed",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": answer, "annotations": []}]}],
                },
            )
        assert path == "messages", path
        if not body.get("stream"):
            return httpx2.Response(200, json=CLAUDE_MESSAGE)
        events = [
            {"type": "message_start", "message": {**CLAUDE_MESSAGE, "content": []}},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hello"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_stop"},
        ]
        return httpx2.Response(
            200,
            text="".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events),
            headers={"content-type": "text/event-stream"},
        )

    return httpx2.MockTransport(reply)


def sent_text(protocol, body):
    item, field = tool_slot(protocol, body["input" if protocol == "openai_responses" else "messages"])
    return item[field]


class LangChainRoutes(TestCase):
    def test_chat_and_responses_create_reach_the_wrapper_but_structured_parse_does_not(self):
        sent, seen = [], []
        with tracing_context(enabled=False), httpx2.Client(transport=transport(sent), trust_env=False) as http:
            source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
            wrapped = copy_and_patch(source, fake_sdk_prepare(seen))
            opts = dict(model="gpt-4o", api_key=KEY, root_client=wrapped, client=wrapped.chat.completions)
            chat = ChatOpenAI(**opts, use_responses_api=False)
            responses = ChatOpenAI(**opts, use_responses_api=True)
            input_messages = history()
            self.assertEqual(chat.invoke(input_messages).content, '{"ok":true}')
            responses.invoke(input_messages)
            self.assertEqual(chat.invoke(input_messages, response_format=Answer).additional_kwargs["parsed"], Answer(ok=True))
            self.assertEqual(responses.invoke(input_messages, response_format=Answer).additional_kwargs["parsed"], Answer(ok=True))
            self.assertEqual(input_messages[-1].content, ORIGINAL)
        self.assertEqual(seen, [("openai_chat", False), ("openai_responses", False)])
        self.assertEqual([path for path, _, _, _ in sent], ["chat/completions", "responses"] * 2)
        self.assertEqual([raw for _, _, _, raw in sent], ["true"] * 4)
        self.assertEqual([sent_text(proto, body) for proto, (_, body, _, _) in zip(
            ["openai_chat", "openai_responses"] * 2, sent, strict=True
        )], [PATCHED, PATCHED, ORIGINAL, ORIGINAL])
        self.assertEqual(sent[2][1]["response_format"]["type"], "json_schema")
        self.assertEqual(sent[3][1]["text"]["format"]["type"], "json_schema")

    def test_anthropic_stream_uses_create_and_explicit_beta_bypasses_base_messages(self):
        sent, seen = [], []
        with tracing_context(enabled=False), httpx2.Client(transport=transport(sent), trust_env=False) as http:
            source = anthropic.Anthropic(api_key=KEY, base_url=ANTHROPIC_BASE, http_client=http, max_retries=0)
            model = ChatAnthropic(model="claude-sonnet-4-6", api_key=KEY, max_tokens=32,
                                  client=copy_and_patch(source, fake_sdk_prepare(seen)))
            self.assertEqual("".join(chunk.text for chunk in model.stream(history())), "hello")
            self.assertEqual(model.invoke(history(), betas=["fixture-2026-01-01"]).content, "hello")
        self.assertEqual(seen, [("anthropic_messages", True)])
        self.assertEqual([path for path, _, _, _ in sent], ["messages", "messages"])
        self.assertEqual([sent_text("anthropic_messages", body) for _, body, _, _ in sent], [PATCHED, ORIGINAL])
        self.assertEqual([beta for _, _, beta, _ in sent], [None, "fixture-2026-01-01"])


class AsyncLangChainRoutes(IsolatedAsyncioTestCase):
    async def test_async_invoke_reaches_each_base_sdk(self):
        sent, seen = [], []
        with tracing_context(enabled=False):
            async with httpx2.AsyncClient(transport=transport(sent), trust_env=False) as http:
                oa = copy_and_patch(openai.AsyncOpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0),
                                    fake_sdk_prepare(seen))
                an = copy_and_patch(
                    anthropic.AsyncAnthropic(api_key=KEY, base_url=ANTHROPIC_BASE, http_client=http, max_retries=0),
                    fake_sdk_prepare(seen),
                )
                await ChatOpenAI(model="gpt-4o", api_key=KEY, use_responses_api=True,
                                 root_async_client=oa, async_client=oa.chat.completions).ainvoke(history())
                chunks = ChatAnthropic(
                    model="claude-sonnet-4-6", api_key=KEY, max_tokens=32, async_client=an,
                ).astream(history())
                self.assertEqual("".join([chunk.text async for chunk in chunks]), "hello")
        self.assertEqual(seen, [("openai_responses", False), ("anthropic_messages", True)])
        self.assertEqual([path for path, _, _, _ in sent], ["responses", "messages"])
        self.assertEqual(sent_text("openai_responses", sent[0][1]), PATCHED)
        self.assertEqual(sent_text("anthropic_messages", sent[1][1]), PATCHED)
