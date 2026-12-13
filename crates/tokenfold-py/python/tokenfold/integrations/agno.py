"""Opt-in lossless preparation at Agno's model invocation boundary."""

from copy import copy
from functools import wraps
from types import MethodType

from agno.models.base import Model
from agno.models.message import Message

from ._tools import _PROTECTED, prepare_tool_result


def prepare_messages(messages, *, on_receipt=None):
    """Return a new list, sharing every message except adopted tool edits."""
    result = []
    for msg in messages:
        if (
            type(msg) is Message and msg.role == "tool" and type(msg.content) is str
            and not msg.tool_call_error and not msg.stop_after_tool_call
            and (msg.tool_name or "").casefold() not in _PROTECTED
            and (msg.name or "").casefold() not in _PROTECTED
            and msg.compressed_content is None and msg.provider_data is None
            and not msg.model_extra and not msg.tool_calls
            and not (msg.audio or msg.images or msg.videos or msg.files)
            and not (msg.reasoning_content or msg.redacted_reasoning_content)
        ):
            content = prepare_tool_result(msg.content, on_receipt=on_receipt)
            if content != msg.content:
                msg = msg.model_copy(update={"content": content})
        result.append(msg)
    return result


def wrap_model(model: Model, *, on_receipt=None) -> Model:
    """Copy a standard Agno model; leave its response loop and stream handles intact."""
    methods = ("invoke", "ainvoke", "invoke_stream", "ainvoke_stream")
    if not isinstance(model, Model) or any(name in vars(model) for name in methods):
        raise TypeError("Expected an Agno model with unmodified invocation methods")

    def wrap(method):
        @wraps(method)
        def invoke(self, *args, **kwargs):
            if "messages" in kwargs:
                kwargs["messages"] = prepare_messages(kwargs["messages"], on_receipt=on_receipt)
            elif args:
                args = (prepare_messages(args[0], on_receipt=on_receipt), *args[1:])
            return method(self, *args, **kwargs)

        return invoke

    # Bind to the copy so internal tool-loop retries also see freshly appended results.
    wrapped = copy(model)
    if wrapped is model:
        raise TypeError("The Agno model must be copyable")
    for name in methods:
        setattr(wrapped, name, MethodType(wrap(getattr(type(model), name)), wrapped))
    return wrapped
