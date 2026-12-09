"""Optional native wrapper integration with the existing pinned mock SDK transports."""

import asyncio
import unittest

import anthropic
import httpx2
import openai

from python_provider_wrap_check import BASE, KEY, ORIGINAL, PATCHED, chat, fake_transport, messages, responses
from tokenfold import _native
from tokenfold._sdk import Tokenfold


def chat_turn():
    args = chat()
    args["messages"].insert(0, {"role": "assistant", "tool_calls": [
        {"id": "one", "type": "function", "function": {"name": "lookup", "arguments": "{}"}},
    ]})
    return args


def response_turn():
    args = responses()
    args["input"].insert(0, {"type": "function_call", "call_id": "one", "name": "lookup", "arguments": "{}"})
    return args


def anthropic_turn():
    args = messages()
    args["messages"].insert(0, {"role": "assistant", "content": [
        {"type": "thinking", "thinking": "opaque fixture", "signature": "unchanged-signature"},
        {"type": "tool_use", "id": "one", "name": "lookup", "input": {}},
    ]})
    args["messages"][1]["content"][0]["cache_control"] = {"type": "ephemeral"}
    return args


def prewarm():
    _native.count("encoding", "o200k_base", "text", "rendered_text", '"prewarm"')


class SyncNativeWrap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        prewarm()

    def test_openai_and_azure_keep_provider_types_and_reprepare_only_each_method(self):
        for client_type, extra in [(openai.OpenAI, {}), (openai.AzureOpenAI, {"api_version": "2024-10-21"})]:
            sent, hooks = [], []
            with self.subTest(client_type=client_type), Tokenfold(on_receipt=lambda r: hooks.append((len(sent), r))) as tf:
                with httpx2.Client(transport=fake_transport(sent, retry_once=True), trust_env=False) as http:
                    source = client_type(api_key=KEY, base_url=BASE, http_client=http, max_retries=1, **extra)
                    wrapped = tf.wrap(source).with_options(default_headers={"x-fixture-copy": "yes"}).copy()
                    self.assertIs(type(wrapped), type(source))
                    self.assertEqual(wrapped.chat.completions.with_raw_response.create(**chat_turn()).parse().id,
                                     "chat_fixture")
                    with wrapped.responses.with_streaming_response.create(**response_turn()) as stream:
                        self.assertEqual(stream.parse().id, "resp_fixture")
                    self.assertEqual(source.chat.completions.create(**chat_turn()).id, "chat_fixture")
                self.assertEqual([b["messages"][1]["content"] if "messages" in b else b["input"][1]["output"]
                                  for _, b, _ in sent], [PATCHED, PATCHED, PATCHED, ORIGINAL])
                self.assertEqual([prior for prior, _ in hooks], [0, 2])
                self.assertEqual(len({receipt["request_id"] for _, receipt in hooks}), 2)
                self.assertEqual(tf.stats().calls, 2)

    def test_anthropic_and_foundry_keep_raw_types_and_opaque_blocks(self):
        for provider in (anthropic.Anthropic, anthropic.AnthropicFoundry):
            with self.subTest(provider=provider), Tokenfold() as tf:
                sent = []
                args = anthropic_turn()
                with httpx2.Client(transport=fake_transport(sent), trust_env=False) as http:
                    source = provider(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
                    wrapped = tf.wrap(source).with_options()
                    self.assertIs(type(wrapped), type(source))
                    raw = wrapped.messages.with_raw_response.create(**args)
                    self.assertEqual(raw.parse().id, "msg_fixture")
                body = sent[0][1]
                self.assertEqual(body["messages"][0]["content"], args["messages"][0]["content"])
                result = body["messages"][1]["content"][0]
                self.assertEqual((result["tool_use_id"], result["content"]), ("one", PATCHED))
                self.assertEqual(result["cache_control"], {"type": "ephemeral"})
                self.assertEqual(tf.stats().changed, 1)

    def test_preserves_provider_failure_without_adding_a_send(self):
        sent = []

        def reject(request):
            self.assertEqual(request.url.host, "provider.invalid")
            sent.append(request)
            return httpx2.Response(400, json={"error": {"message": "fixture refusal"}})

        with Tokenfold() as tf, httpx2.Client(transport=httpx2.MockTransport(reject), trust_env=False) as http:
            source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
            with self.assertRaises(openai.BadRequestError) as raised:
                tf.wrap(source).chat.completions.create(**chat_turn())
            self.assertEqual(raised.exception.status_code, 400)
            self.assertEqual((tf.stats().calls, len(sent)), (1, 1))


class AsyncNativeWrap(unittest.IsolatedAsyncioTestCase):
    @classmethod
    def setUpClass(cls):
        prewarm()

    async def test_async_anthropic_factory_and_openai_cancellation(self):
        sent, hooks = [], []
        with Tokenfold(on_receipt=lambda _: hooks.append(len(sent))) as tf:
            async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as http:
                claude = anthropic.AsyncAnthropic(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
                wrapped = tf.wrap(claude).copy()
                stream_manager = wrapped.messages.stream(**anthropic_turn())
                self.assertIs(type(stream_manager), anthropic.AsyncMessageStreamManager)
                self.assertEqual(sent, [])
                async with stream_manager as stream:
                    self.assertEqual("".join([text async for text in stream.text_stream]), "hello")
                first_result = sent[0][1]["messages"][1]["content"][0]
                self.assertEqual(first_result["content"], PATCHED)
                self.assertEqual(first_result["cache_control"], {"type": "ephemeral"})

                source = openai.AsyncOpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
                wrapped = tf.wrap(source)
                pending = asyncio.create_task(wrapped.chat.completions.create(**chat_turn()))
                pending.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await pending
                self.assertEqual((len(sent), tf.stats().calls), (1, 1))
                self.assertEqual(hooks, [0])
                raw = await wrapped.chat.completions.with_raw_response.create(**chat_turn())
                self.assertEqual(raw.parse().id, "chat_fixture")
                self.assertEqual(sent[1][1]["messages"][1]["content"], PATCHED)
                self.assertEqual(hooks, [0, 1])


if __name__ == "__main__":
    unittest.main()
