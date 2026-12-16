"""Opt-in preparation of Bedrock Converse kwargs before the caller's SDK signs."""

from os import getenv
import re
from time import monotonic
from typing import TypeVar, cast

from .._sdk import Tokenfold, TokenfoldError

_T = TypeVar("_T")
_MAX_TEXT_BYTES = 32 * 1024
_MAX_TEXT_BLOCKS = 32
_MAX_ITEMS = 128
_MAX_DICT_BYTES = 4096
_TOOL_ID = re.compile(r"[a-zA-Z0-9_.:-]{1,64}")
_TOOL_NAME = re.compile(r"[a-zA-Z0-9_-]{1,64}")
_MESSAGE_KINDS = frozenset({"text", "toolUse", "toolResult", "image", "document", "audio", "video",
                           "guardContent", "citationsContent", "searchResult"})


class _Unsupported(ValueError):
    pass


class _Shape:
    """Bound the inspected structure; never traverse opaque provider values."""

    def __init__(self):
        self.remaining = 4096

    def spend(self, units):
        self.remaining -= units
        if self.remaining < 0:
            raise _Unsupported

    def mapping(self, value):
        if type(value) is not dict or dict.__sizeof__(value) > _MAX_DICT_BYTES:
            raise _Unsupported
        self.spend(1 + dict.__sizeof__(value) // 32)
        if any(type(key) is not str for key in value):
            raise _Unsupported
        return value

    def sequence(self, value):
        if type(value) is not list or len(value) > _MAX_ITEMS:
            raise _Unsupported
        self.spend(1 + len(value))
        return value

    def union(self, value, allowed):
        value = self.mapping(value)
        if len(value) != 1:
            raise _Unsupported
        kind, body = next(iter(value.items()))
        # Protected reasoning and cache checkpoints are intentionally not in the allowlists.
        if kind not in allowed:
            raise _Unsupported
        return kind, body

    def tool_id(self, value):
        identifier = self.mapping(value).get("toolUseId")
        if type(identifier) is not str or _TOOL_ID.fullmatch(identifier) is None:
            raise _Unsupported
        return identifier


def _latest(params, shape):
    model = params.get("modelId")
    if type(model) is not str or not model or "guardrailConfig" in params:
        raise _Unsupported
    for part in shape.sequence(params.get("system", [])):
        shape.union(part, ("text", "guardContent"))
    tool_config = shape.mapping(params.get("toolConfig", {}))
    for tool in shape.sequence(tool_config.get("tools", [])):
        shape.union(tool, ("toolSpec",))

    messages = shape.sequence(params.get("messages"))
    if len(messages) < 2:
        raise _Unsupported
    turns = []
    for message in messages:
        message = shape.mapping(message)
        role = message.get("role")
        if type(role) is not str or role not in ("user", "assistant"):
            raise _Unsupported
        content = [shape.union(part, _MESSAGE_KINDS) for part in shape.sequence(message.get("content"))]
        turns.append((role, content))
    (calling_role, calls), (result_role, results) = turns[-2:]
    if calling_role != "assistant" or result_role != "user":
        raise _Unsupported

    expected = set()
    for kind, call in calls:
        if kind == "text":
            continue
        if kind != "toolUse":
            raise _Unsupported
        identifier = shape.tool_id(call)
        name = call.get("name")
        if (identifier in expected or "type" in call or "input" not in call
                or type(name) is not str or _TOOL_NAME.fullmatch(name) is None):
            raise _Unsupported
        expected.add(identifier)
    for _, older in turns[:-2]:
        for kind, part in older:
            if kind in ("toolUse", "toolResult") and shape.tool_id(part) in expected:
                raise _Unsupported

    found, selected = set(), []
    text_bytes = _MAX_TEXT_BYTES
    for kind, result in results:
        if kind != "toolResult":
            raise _Unsupported
        identifier = shape.tool_id(result)
        status = result.get("status", "success")
        if (identifier not in expected or identifier in found or "type" in result
                or type(status) is not str or status != "success"):
            raise _Unsupported
        found.add(identifier)
        blocks = shape.sequence(result.get("content"))
        if not blocks:
            raise _Unsupported
        for block in blocks:
            _, text = shape.union(block, ("text",))
            if type(text) is not str or len(text) > text_bytes or len(selected) == _MAX_TEXT_BLOCKS:
                raise _Unsupported
            text_bytes -= len(text.encode("utf-8"))
            if text_bytes < 0:
                raise _Unsupported
            selected.append(text)
    if not expected or expected != found:
        raise _Unsupported
    return messages, selected


def prepare_converse(params: _T) -> _T:
    """Return keywords for a caller-owned Converse or ConverseStream invocation.

    Only the newest complete, unsigned, uncached client-tool exchange is eligible.
    Unsupported inputs and unproved changes return the original object unchanged.
    """
    if getenv("TOKENFOLD_SDK_OFF") == "1":
        return params
    deadline = monotonic() + 0.25
    try:
        shape = _Shape()
        messages, selected = _latest(shape.mapping(params), shape)
        output = []
        with Tokenfold() as client:
            for text in selected:
                remaining_ms = int((deadline - monotonic()) * 1000)
                if remaining_ms < 1:
                    return params
                decision = client.prepare(text, format="json", fidelity="lossless", representation="json",
                                          compressors=["json_minify"], policy={"deadline_ms": remaining_ms})
                applied = [stage["id"] for stage in decision.receipt["transforms"] if stage["status"] == "applied"]
                if (decision.changed and applied != ["json_minify"]) or decision.reason in ("deadline", "env_off"):
                    return params
                output.append(decision.output if decision.changed else text)
        if monotonic() >= deadline or output == selected:
            return params

        # Native calls release the GIL. Recheck the whole shape after preparation.
        shape = _Shape()
        current, current_text = _latest(shape.mapping(params), shape)
        if (current is not messages or current_text != selected or monotonic() >= deadline
                or getenv("TOKENFOLD_SDK_OFF") == "1"):
            return params

        last = messages[-1]
        transformed = iter(output)
        content = []
        for block in last["content"]:
            result = block["toolResult"]
            original = result["content"]
            updated = [part if (text := next(transformed)) == part["text"] else {"text": text}
                       for part in original]
            if all(before is after for before, after in zip(original, updated)):
                content.append(block)
            else:
                content.append({"toolResult": {**result, "content": updated}})
        return cast(_T, {**params, "messages": [*messages[:-1], {**last, "content": content}]})
    except (_Unsupported, UnicodeError, TokenfoldError, KeyError, IndexError, StopIteration):
        return params
