"""Prepare only successful, unprotected tool messages."""

from langchain_core.messages import ToolMessage

from .._tools import _PROTECTED, prepare_tool_result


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
