"""Opt-in preparation for CrewAI @tool results."""

from functools import wraps
from inspect import iscoroutinefunction

from crewai.tools.base_tool import Tool

from ._tools import _PROTECTED, prepare_tool_result


def _prepare(tool, on_receipt):
    # Copying a usage-limited tool would create a second independent allowance.
    if (type(tool) is not Tool or tool.result_as_answer or tool.max_usage_count is not None
            or tool.name.casefold() in _PROTECTED):
        return tool

    def result(value):
        return prepare_tool_result(value, on_receipt=on_receipt) if type(value) is str else value

    if iscoroutinefunction(tool.func):
        @wraps(tool.func)
        async def run(*args, **kwargs):
            return result(await tool.func(*args, **kwargs))
    else:
        @wraps(tool.func)
        def run(*args, **kwargs):
            return result(tool.func(*args, **kwargs))

    return tool.model_copy(update={"func": run})


def prepare_tools(tools, *, on_receipt=None):
    """Copy stock tools without changing their schemas, argument validation or errors."""
    return [_prepare(tool, on_receipt) for tool in tools]
