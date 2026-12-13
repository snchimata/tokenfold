"""Accept only JSON whitespace savings for successful tool results."""

import re
from dataclasses import replace

from langchain_core.messages import ToolMessage

from ..._sdk import InputError, prepare

_PARTS = re.compile(r'"(?:[^"\\]|\\.)*"|[ \t\r\n]+')
_PROTECTED = {"read", "edit", "write", "multiedit", "notebookedit"}


def _compact(text):
    return _PARTS.sub(lambda m: m[0] if m[0].startswith('"') else "", text)


def prepare_tool_result(text: str, *, on_receipt=None) -> str:
    if not text.lstrip().startswith(("{", "[")):
        return text
    try:
        decision = prepare(text, format="json", fidelity="lossless", representation="json")
    except InputError:
        return text
    if any(step["id"] == "secret_redaction" and step["status"] == "applied"
           for step in decision.receipt.get("transforms", [])):
        raise ValueError("Sensitive tool result refused")
    if not decision.changed or not decision.saved or decision.saved < 0:
        return text
    if _compact(text) != _compact(decision.output):
        return text
    if on_receipt is not None:
        on_receipt(replace(decision, output=""))
    return decision.output


def prepare_tool_messages(messages, *, on_receipt=None):
    result = []
    for msg in messages:
        if (type(msg) is ToolMessage and msg.status == "success"
                and type(msg.content) is str and not msg.additional_kwargs
                and (msg.name or "").casefold() not in _PROTECTED):
            content = prepare_tool_result(msg.content, on_receipt=on_receipt)
            if content != msg.content:
                msg = msg.model_copy(update={"content": content})
        result.append(msg)
    return result
