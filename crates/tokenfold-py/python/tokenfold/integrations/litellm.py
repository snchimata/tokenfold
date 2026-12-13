"""Opt-in LiteLLM proxy callback for completed Chat Completions tool turns."""

import asyncio

from litellm.integrations.custom_logger import CustomLogger

from ._tools import _PROTECTED, prepare_tool_result


def _prepare(data, on_receipt):
    messages = data.get("messages")
    if type(messages) is not list or len(messages) < 2:
        return data
    start = len(messages)
    while start and type(messages[start - 1]) is dict and messages[start - 1].get("role") == "tool":
        start -= 1
    if not start or start == len(messages):
        return data
    assistant = messages[start - 1]
    if type(assistant) is not dict or assistant.get("role") != "assistant":
        return data
    calls = assistant.get("tool_calls")
    if type(calls) is not list or len(calls) != len(messages) - start:
        return data
    names = {}
    for call in calls:
        if type(call) is not dict or call.get("type") != "function" or type(call.get("function")) is not dict:
            return data
        key, name = call.get("id"), call["function"].get("name")
        if type(key) is not str or not key or key in names or type(name) is not str or not name:
            return data
        names[key] = name
    edits = []
    for index in range(start, len(messages)):
        message = messages[index]
        key = message.get("tool_call_id")
        if type(key) is not str or key not in names:
            return data
        name = names.pop(key)
        if (name.casefold() not in _PROTECTED and type(message.get("content")) is str
                and message.keys() <= {"role", "tool_call_id", "content", "name"}
                and message.get("name", name) == name):
            edits.append(index)

    changed = None
    for index in edits:
        message = messages[index]
        text = prepare_tool_result(message["content"], on_receipt=on_receipt)
        if text != message["content"]:
            if changed is None:
                changed = messages.copy()
            changed[index] = {**message, "content": text}
    return data if changed is None else {**data, "messages": changed}


class TokenfoldCallback(CustomLogger):
    """Leave proxy metadata, authentication, routing and response handling to LiteLLM."""

    def __init__(self, *, on_receipt=None):
        super().__init__(turn_off_message_logging=True)
        self.on_receipt = on_receipt

    async def async_pre_call_hook(self, user_api_key_dict, cache, data, call_type):
        if (call_type not in ("completion", "acompletion") or type(data) is not dict
                or any(key in data for key in ("cache_control", "prompt_cache_key", "cached_content"))):
            return data
        return await asyncio.to_thread(_prepare, data, self.on_receipt)
