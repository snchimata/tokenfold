"""Copy-and-patch experiment for named SDK classes; not imported by Tokenfold."""

from functools import wraps
from inspect import iscoroutinefunction, unwrap

import anthropic
import openai


def patch(method, protocol, prepare):
    def prepared(kwargs):
        try:
            return prepare(protocol, kwargs)
        except Exception:
            return kwargs

    if iscoroutinefunction(unwrap(method)):
        @wraps(method)
        async def call(*args, **kwargs):
            return await method(*args, **prepared(kwargs))
    else:
        @wraps(method)
        def call(*args, **kwargs):
            return method(*args, **prepared(kwargs))
    return call


def copy_and_patch(source, prepare):
    return patch_fresh_client(source.copy(), prepare)


def patch_fresh_client(client, prepare):
    if type(client) in (openai.OpenAI, openai.AsyncOpenAI, openai.AzureOpenAI, openai.AsyncAzureOpenAI):
        chat = client.chat.completions
        chat.create = patch(chat.create, "openai_chat", prepare)
        responses = client.responses
        responses.create = patch(responses.create, "openai_responses", prepare)
    elif type(client) in (anthropic.Anthropic, anthropic.AsyncAnthropic):
        messages = client.messages
        messages.create = patch(messages.create, "anthropic_messages", prepare)
        # The provider StreamManager is built synchronously; the helper bypasses create().
        messages.stream = patch(messages.stream, "anthropic_messages", prepare)
    else:
        raise TypeError("unprobed provider client class")

    original_copy = client.copy

    @wraps(original_copy)
    def copied(*args, **kwargs):
        return patch_fresh_client(original_copy(*args, **kwargs), prepare)

    client.copy = client.with_options = copied
    return client
