"""Opt-in W8 experiment. Run the named tests with the provider pins installed."""

import asyncio
import json
import unittest

import anthropic
import httpx2
import openai

from python_provider_wrap_probe import copy_and_patch

ORIGINAL = '{ "rows" : [ 1, 2 ] }'
PATCHED = '{"rows":[1,2]}'
BASE = "https://provider.invalid/v1"
KEY = "synthetic-credential-for-mocked-transport"

CLAUDE_MESSAGE = {
    "id": "msg_fixture",
    "type": "message",
    "role": "assistant",
    "model": "claude-sonnet-4-6",
    "content": [{"type": "text", "text": "hello"}],
    "stop_reason": "end_turn",
    "stop_sequence": None,
    "usage": {"input_tokens": 6, "output_tokens": 1},
}


def fake_transport(sent, retry_once=False):
    def reply(request):
        assert request.url.host == "provider.invalid"
        body = json.loads(request.content)
        sent.append((request.url.path, body, request.headers.get("x-fixture-copy")))
        if retry_once and len(sent) == 1:
            return httpx2.Response(503, json={"error": {"message": "fixture retry"}}, headers={"retry-after": "0.001"})
        if request.url.path.endswith(("/messages", ":rawPredict", "/invoke")):
            if body.get("stream"):
                events = [
                    ("message_start", {"message": {**CLAUDE_MESSAGE, "content": []}}),
                    ("content_block_start", {"index": 0, "content_block": {"type": "text", "text": ""}}),
                    ("content_block_delta", {"index": 0, "delta": {"type": "text_delta", "text": "hello"}}),
                    ("content_block_stop", {"index": 0}),
                    ("message_stop", {}),
                ]
                sse = "".join(
                    f"event: {kind}\ndata: {json.dumps({'type': kind, **data})}\n\n"
                    for kind, data in events
                )
                return httpx2.Response(200, text=sse, headers={"content-type": "text/event-stream"})
            return httpx2.Response(200, json=CLAUDE_MESSAGE)
        if request.url.path.endswith("/responses"):
            return httpx2.Response(200, json={"id": "resp_fixture", "object": "response", "output": []})
        assert request.url.path.endswith("/chat/completions")
        return httpx2.Response(
            200,
            json={"id": "chat_fixture", "object": "chat.completion", "choices": []},
        )

    return httpx2.MockTransport(reply)


def chat():
    return {
        "model": "gpt-4o",
        "messages": [{"role": "tool", "tool_call_id": "one", "content": ORIGINAL}],
        "tools": [{"type": "function", "function": {"name": "lookup", "parameters": {}}}],
    }


def responses():
    return {
        "model": "gpt-4o",
        "input": [{"type": "function_call_output", "call_id": "one", "output": ORIGINAL}],
    }


def messages():
    return {
        "model": "claude-sonnet-4-6",
        "max_tokens": 32,
        "messages": [
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "one", "content": ORIGINAL}]}
        ],
    }


def prepare_spy(seen):
    def prepare(protocol, kwargs):
        seen.append((protocol, kwargs))
        if protocol == "openai_chat":
            return {**kwargs, "messages": [{**kwargs["messages"][0], "content": PATCHED}]}
        if protocol == "openai_responses":
            return {**kwargs, "input": [{**kwargs["input"][0], "output": PATCHED}]}
        assert protocol == "anthropic_messages"
        block = {**kwargs["messages"][0]["content"][0], "content": PATCHED}
        return {**kwargs, "messages": [{**kwargs["messages"][0], "content": [block]}]}

    return prepare


class SyncProviderWrap(unittest.TestCase):
    def test_chat_and_responses_remain_native_on_copies_and_variant_views(self):
        sent, seen = [], []
        with httpx2.Client(transport=fake_transport(sent), trust_env=False) as transport:
            source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=transport, max_retries=0)
            original_view = source.chat.completions
            original_raw = original_view.with_raw_response
            wrapped = copy_and_patch(source, prepare_spy(seen))
            self.assertIs(type(wrapped), type(source))
            self.assertIsNot(wrapped, source)
            self.assertIs(source.chat.completions, original_view)
            self.assertIs(original_view.with_raw_response, original_raw)

            args = chat()
            self.assertEqual(wrapped.chat.completions.create(**args).id, "chat_fixture")
            self.assertIs(seen[0][1]["messages"], args["messages"])
            self.assertIs(seen[0][1]["tools"], args["tools"])
            self.assertEqual(args["messages"][0]["content"], ORIGINAL)
            copied = wrapped.with_options(default_headers={"x-fixture-copy": "yes"}).copy()
            self.assertIs(type(copied), type(source))
            self.assertEqual(copied.responses.with_raw_response.create(**responses()).parse().id, "resp_fixture")
            with copied.chat.completions.with_streaming_response.create(**args) as raw:
                self.assertEqual(raw.parse().id, "chat_fixture")
            self.assertEqual(source.chat.completions.create(**args).id, "chat_fixture")

        self.assertEqual([protocol for protocol, _ in seen], ["openai_chat", "openai_responses", "openai_chat"])
        self.assertEqual(
            [body["messages"][0]["content"] if "messages" in body else body["input"][0]["output"]
             for _, body, _ in sent],
            [PATCHED, PATCHED, PATCHED, ORIGINAL],
        )
        self.assertEqual([header for _, _, header in sent], [None, "yes", "yes", None])

    def test_anthropic_stream_is_lazy_and_prepares_exactly_once(self):
        sent, seen = [], []
        with httpx2.Client(transport=fake_transport(sent), trust_env=False) as transport:
            source = anthropic.Anthropic(api_key=KEY, base_url=BASE, http_client=transport, max_retries=0)
            wrapped = copy_and_patch(source, prepare_spy(seen))
            self.assertIs(type(wrapped), type(source))
            args = messages()
            baseline_manager = source.messages.stream(**args)
            manager = wrapped.with_options().messages.stream(**args)
            self.assertIs(type(manager), type(baseline_manager))
            self.assertEqual(sent, [])
            with manager as stream:
                self.assertEqual("".join(stream.text_stream), "hello")
            self.assertEqual(wrapped.messages.with_raw_response.create(**args).parse().id, "msg_fixture")

        self.assertEqual([protocol for protocol, _ in seen], ["anthropic_messages"] * 2)
        self.assertEqual([body["messages"][0]["content"][0]["content"] for _, body, _ in sent], [PATCHED, PATCHED])
        self.assertEqual(args["messages"][0]["content"][0]["content"], ORIGINAL)

    def test_preparation_fault_does_not_retry_or_change_arguments(self):
        sent, seen = [], []

        def fail(protocol, kwargs):
            seen.append((protocol, kwargs))
            raise RuntimeError("synthetic local fault")

        with httpx2.Client(transport=fake_transport(sent), trust_env=False) as transport:
            source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=transport, max_retries=0)
            args = chat()
            self.assertEqual(copy_and_patch(source, fail).chat.completions.create(**args).id, "chat_fixture")
        self.assertEqual(len(seen), 1)
        self.assertEqual(len(sent), 1)
        self.assertEqual(sent[0][1], args)

    def test_azure_copy_preserves_type_and_provider_retry_is_not_reprepared(self):
        sent, seen = [], []
        with httpx2.Client(transport=fake_transport(sent, retry_once=True), trust_env=False) as transport:
            source = openai.AzureOpenAI(
                api_key=KEY, api_version="2024-10-21", base_url=BASE, http_client=transport, max_retries=1,
            )
            hooks_before = tuple(transport.event_hooks["request"])
            wrapped = copy_and_patch(source, prepare_spy(seen)).with_options()
            self.assertIs(type(wrapped), type(source))
            self.assertEqual(wrapped.chat.completions.create(**chat()).id, "chat_fixture")
            self.assertEqual(tuple(transport.event_hooks["request"]), hooks_before)
        self.assertEqual([protocol for protocol, _ in seen], ["openai_chat"])
        self.assertEqual([body["messages"][0]["content"] for _, body, _ in sent], [PATCHED, PATCHED])


class AsyncProviderWrap(unittest.IsolatedAsyncioTestCase):
    async def test_async_openai_views_and_cancellation_before_dispatch(self):
        sent, seen = [], []
        async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as transport:
            source = openai.AsyncOpenAI(api_key=KEY, base_url=BASE, http_client=transport, max_retries=0)
            wrapped = copy_and_patch(source, prepare_spy(seen))
            self.assertIs(type(wrapped), type(source))
            pending = asyncio.create_task(wrapped.chat.completions.create(**chat()))
            pending.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await pending
            self.assertEqual((seen, sent), ([], []))
            raw = await wrapped.copy().chat.completions.with_raw_response.create(**chat())
            self.assertEqual(raw.parse().id, "chat_fixture")
            async with wrapped.responses.with_streaming_response.create(**responses()) as response:
                self.assertEqual((await response.parse()).id, "resp_fixture")
        self.assertEqual([protocol for protocol, _ in seen], ["openai_chat", "openai_responses"])
        self.assertEqual([sent[0][1]["messages"][0]["content"], sent[1][1]["input"][0]["output"]],
                         [PATCHED, PATCHED])

    async def test_async_anthropic_factory_is_not_a_coroutine(self):
        sent, seen = [], []
        async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as transport:
            source = anthropic.AsyncAnthropic(api_key=KEY, base_url=BASE, http_client=transport, max_retries=0)
            wrapped = copy_and_patch(source, prepare_spy(seen))
            self.assertIs(type(wrapped), type(source))
            args = messages()
            manager = wrapped.with_options().messages.stream(**args)
            baseline = source.messages.stream(**args)
            self.assertIs(type(manager), type(baseline))
            self.assertEqual(sent, [])
            async with manager as stream:
                self.assertEqual("".join([part async for part in stream.text_stream]), "hello")
            response = await wrapped.messages.create(**args)
            self.assertEqual(response.id, "msg_fixture")
            async with baseline as stream:
                self.assertEqual("".join([part async for part in stream.text_stream]), "hello")
        self.assertEqual([protocol for protocol, _ in seen], ["anthropic_messages"] * 2)
        self.assertEqual(
            [body["messages"][0]["content"][0]["content"] for _, body, _ in sent],
            [PATCHED, PATCHED, ORIGINAL],
        )

    async def test_async_azure_preserves_type_and_responses_call(self):
        sent, seen = [], []
        async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as transport:
            source = openai.AsyncAzureOpenAI(
                api_key=KEY, api_version="2024-10-21", base_url=BASE, http_client=transport, max_retries=0,
            )
            wrapped = copy_and_patch(source, prepare_spy(seen)).copy()
            self.assertIs(type(wrapped), type(source))
            self.assertEqual((await wrapped.responses.create(**responses())).id, "resp_fixture")
        self.assertEqual([protocol for protocol, _ in seen], ["openai_responses"])
        self.assertEqual([body["input"][0]["output"] for _, body, _ in sent], [PATCHED])
