"""Official provider SDK wrapper compatibility with pinned mock transports."""

import asyncio
import json
import os
import unittest
from importlib.metadata import distribution, version
from pathlib import Path
from tempfile import TemporaryDirectory

import anthropic
import httpx2
import openai
import tokenfold

from python_provider_wrap_check import BASE, KEY, ORIGINAL, PATCHED, chat, fake_transport, messages, responses
from tokenfold import InputError, RETRIEVE_TOOL_NAME, Tokenfold, _native


def verify_installed_wheel():
    wheel = distribution("tokenfold")
    installed_files = {wheel.locate_file(entry).resolve() for entry in wheel.files or () if entry.hash is not None}
    if not wheel.read_text("WHEEL") or any(
        Path(module.__file__).resolve() not in installed_files for module in (tokenfold, _native)
    ):
        raise RuntimeError("Expected the public Tokenfold package and native extension from the installed wheel")
    print("Installed wheel compatibility: " + ", ".join(
        f"{name}=={version(name)}" for name in ("tokenfold", "openai", "anthropic", "httpx2")
    ), flush=True)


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


def cloud_cases(async_client=False):
    prefix = "Async" if async_client else ""
    for name, fields, suffix in (
        ("AnthropicFoundry", {"api_key": KEY}, "/messages"),
        ("AnthropicVertex", {"access_token": KEY, "project_id": "fixture", "region": "us-central1"}, ":rawPredict"),
        ("AnthropicBedrock", {"api_key": KEY, "aws_region": "us-east-1"}, "/invoke"),
    ):
        yield getattr(anthropic, prefix + name), fields, suffix


def verify_cloud_tool_text(case, sent, suffix):
    case.assertEqual(len(sent), 1)
    path, body, _ = sent[0]
    case.assertTrue(path.endswith(suffix), path)
    tool = body["messages"][1]["content"][0]
    case.assertEqual(tool["content"], PATCHED)
    case.assertEqual(tool["cache_control"], {"type": "ephemeral"})


class SyncNativeWrap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        prewarm()

    def test_openai_reversible_tool_loop_returns_the_exact_requested_row(self):
        rows = [{"id": i, "note": "fixture tool detail, " * 35} for i in range(20)]
        original = json.dumps({"rows": rows}, separators=(",", ":"))
        args = chat_turn()
        args["messages"][1]["content"] = original
        args["tools"].append(Tokenfold.retrieve_tool("openai_chat"))
        call_id = "retrieve-fixture"
        expected_rows = []
        requests = []

        def provider(request):
            self.assertEqual(request.url.host, "provider.invalid")
            self.assertTrue(request.url.path.endswith("/chat/completions"))
            body = json.loads(request.content)
            requests.append(body)
            self.assertEqual(body["tools"], args["tools"])
            if len(requests) == 1:
                marker_rows = json.loads(body["messages"][1]["content"])["rows"]
                indexed = [(index, row) for index, row in enumerate(marker_rows) if "$tf_ref" in row]
                self.assertTrue(indexed, "the provider must see a committed row reference")
                index, marker = indexed[0]
                expected_rows.append(json.dumps(rows[index], separators=(",", ":")))
                message = {"role": "assistant", "content": None, "tool_calls": [{
                    "id": call_id, "type": "function", "function": {
                        "name": RETRIEVE_TOOL_NAME,
                        "arguments": json.dumps({"ref": json.dumps(marker), "query": None}),
                    },
                }]}
                finish_reason = "tool_calls"
            else:
                self.assertEqual(len(requests), 2, "the wrapper must not run the tool loop itself")
                self.assertEqual(body["messages"][-1], {
                    "role": "tool", "tool_call_id": call_id, "content": expected_rows[0],
                })
                message = {"role": "assistant", "content": "exact original received"}
                finish_reason = "stop"
            return httpx2.Response(200, json={
                "id": f"chat_fixture_{len(requests)}", "object": "chat.completion", "created": 1,
                "model": "gpt-4o", "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
            })

        with TemporaryDirectory() as path, Tokenfold(store=True, data_dir=path) as tf:
            with httpx2.Client(transport=httpx2.MockTransport(provider), trust_env=False) as http:
                source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
                send = tf.wrap(source, fidelity="reversible",
                               policy={"keep_ratio": 0.1, "deadline_ms": 3000}).chat.completions.create
                [call] = send(**args).choices[0].message.tool_calls
                self.assertEqual(len(requests), 1)
                self.assertEqual((call.id, call.function.name), (call_id, RETRIEVE_TOOL_NAME))
                retrieval = json.loads(call.function.arguments)
                restored = tf.restore(retrieval["ref"], query=retrieval["query"])
                self.assertEqual(restored.encode(), expected_rows[0].encode())
                self.assertEqual(args["messages"][1]["content"], original)
                continuation = [*args["messages"], {"role": "assistant", "tool_calls": [{
                    "id": call.id, "type": "function", "function": {
                        "name": call.function.name, "arguments": call.function.arguments,
                    },
                }]}, {"role": "tool", "tool_call_id": call.id, "content": restored}]
                done = send(**{**args, "messages": continuation})
                self.assertEqual(done.choices[0].message.content, "exact original received")
            self.assertEqual((tf.stats().calls, len(requests)), (2, 2))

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


    def test_sync_anthropic_stream_factory_keeps_native_type_and_lazy_send(self):
        sent = []
        with Tokenfold() as tf, httpx2.Client(transport=fake_transport(sent), trust_env=False) as http:
            source = anthropic.Anthropic(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
            wrapped = tf.wrap(source, protocol="anthropic_messages").with_options()
            args = anthropic_turn()
            manager = wrapped.messages.stream(**args)
            self.assertIs(type(manager), type(source.messages.stream(**args)))
            self.assertFalse(sent)
            with manager as stream:
                self.assertEqual("".join(stream.text_stream), "hello")
            self.assertEqual(sent[0][1]["messages"][1]["content"][0]["content"], PATCHED)
            self.assertEqual((tf.stats().calls, len(sent)), (1, 1))

    def test_sync_anthropic_cloud_copies_use_mocked_provider_routes(self):
        for provider, fields, suffix in cloud_cases():
            sent = []
            with self.subTest(provider=provider), Tokenfold() as tf:
                with httpx2.Client(transport=fake_transport(sent), trust_env=False) as http:
                    source = provider(base_url=BASE, http_client=http, max_retries=0, **fields)
                    wrapped = tf.wrap(source).with_options().copy()
                    self.assertIs(type(wrapped), type(source))
                    self.assertEqual(wrapped.messages.create(**anthropic_turn()).id, "msg_fixture")
                verify_cloud_tool_text(self, sent, suffix)
                self.assertEqual((tf.stats().calls, tf.stats().changed), (1, 1))

    def test_anthropic_tool_runner_stays_native_and_leaves_input_unmodified(self):
        sent = []
        with Tokenfold() as tf, httpx2.Client(transport=fake_transport(sent), trust_env=False) as http:
            source = anthropic.Anthropic(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
            args = {**anthropic_turn(), "tools": []}
            runner = tf.wrap(source).beta.messages.tool_runner(**args)
            self.assertIs(type(runner), type(source.beta.messages.tool_runner(**args)))
            self.assertFalse(sent)
            self.assertEqual([message.id for message in runner], ["msg_fixture"])
            self.assertEqual(sent[0][1]["messages"][1]["content"][0]["content"], ORIGINAL)
            self.assertEqual((tf.stats().calls, tf.stats().unwrapped_calls, len(sent)), (0, 1, 1))

    def test_openai_unwrapped_helpers_send_original_input_and_count_once(self):
        sent = []
        response = fake_transport(sent)

        def reply(request):
            self.assertEqual(request.url.host, "provider.invalid")
            if not request.url.path.endswith("/embeddings"):
                return response.handle_request(request)
            return httpx2.Response(200, json={
                "object": "list", "data": [{"object": "embedding", "index": 0, "embedding": [1.0]}],
                "model": "fixture", "usage": {"prompt_tokens": 1, "total_tokens": 1},
            })

        with Tokenfold() as tf, httpx2.Client(transport=httpx2.MockTransport(reply), trust_env=False) as http:
            source = openai.OpenAI(api_key=KEY, base_url=BASE, http_client=http, max_retries=0)
            with self.assertRaises(InputError) as wrong:
                tf.wrap(source, protocol="anthropic_messages")
            self.assertEqual(wrong.exception.code, "unknown_client")
            wrapped = tf.wrap(source).with_options().copy()
            args = chat_turn()
            args.pop("tools")  # The provider parser requires strict schemas when tools are supplied.
            with self.assertLogs("tokenfold._sdk", level="DEBUG") as logs:
                for _ in range(2):
                    self.assertEqual(wrapped.chat.completions.parse(**args).id, "chat_fixture")
                self.assertEqual(wrapped.embeddings.create(
                    model="fixture", input="ordinary text", encoding_format="float",
                ).data[0].embedding, [1.0])
            self.assertEqual([item[1]["messages"][1]["content"] for item in sent], [ORIGINAL] * 2)
            self.assertEqual((tf.stats().calls, tf.stats().unwrapped_calls), (0, 3))
            self.assertEqual(len(logs.output), 2)
            self.assertIn("chat.completions.parse", logs.output[0])
            self.assertIn("embeddings.create", logs.output[1])
            self.assertNotIn("ordinary text", str(logs.output))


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


    async def test_async_azure_responses_raw_and_streaming_response_views(self):
        sent = []
        async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as http:
            source = openai.AsyncAzureOpenAI(
                api_key=KEY, api_version="2024-10-21", base_url=BASE, http_client=http, max_retries=0,
            )
            with Tokenfold() as tf:
                wrapped = tf.wrap(source, protocol="openai_responses").copy()
                self.assertIs(type(wrapped), type(source))
                raw = await wrapped.responses.with_raw_response.create(**response_turn())
                self.assertEqual(raw.parse().id, "resp_fixture")
                async with wrapped.responses.with_streaming_response.create(**response_turn()) as reply:
                    self.assertEqual((await reply.parse()).id, "resp_fixture")
                self.assertEqual((await wrapped.chat.completions.create(**chat_turn())).id, "chat_fixture")
                self.assertEqual((await wrapped.responses.parse(**response_turn())).id, "resp_fixture")
                self.assertEqual(tf.stats().calls, 2)
                self.assertEqual(tf.stats().unwrapped_calls, 1)
                self.assertEqual([b["input"][1]["output"] for _, b, _ in sent[:2]], [PATCHED] * 2)
                self.assertEqual(sent[2][1]["messages"][1]["content"], ORIGINAL)
                self.assertEqual(sent[3][1]["input"][1]["output"], ORIGINAL)

    async def test_anthropic_cloud_copies_use_mocked_provider_routes(self):
        for provider, fields, suffix in cloud_cases(async_client=True):
            sent = []
            with self.subTest(provider=provider), Tokenfold() as tf:
                async with httpx2.AsyncClient(transport=fake_transport(sent), trust_env=False) as http:
                    source = provider(base_url=BASE, http_client=http, max_retries=0, **fields)
                    wrapped = tf.wrap(source).with_options().copy()
                    self.assertIs(type(wrapped), type(source))
                    self.assertEqual((await wrapped.messages.create(**anthropic_turn())).id, "msg_fixture")
                verify_cloud_tool_text(self, sent, suffix)
                self.assertEqual((tf.stats().calls, tf.stats().changed), (1, 1))


if __name__ == "__main__":
    if os.environ.get("TOKENFOLD_TEST_INSTALLED_WHEEL") == "1":
        verify_installed_wheel()
    unittest.main()
