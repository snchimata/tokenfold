"""Opt-in preparation for stock AutoGen Core function tools."""

from copy import copy
from functools import wraps

from autogen_core.tools import FunctionTool

from ._tools import _PROTECTED, prepare_tool_result


def _prepare_tool(tool, on_receipt):
    if type(tool) is not FunctionTool or tool.name.casefold() in _PROTECTED or "run" in vars(tool):
        return tool

    # Leave run_json in charge of schema validation, tracing and cancellation.
    @wraps(tool.run)
    async def run(args, cancellation_token):
        value = await tool.run(args, cancellation_token)
        return prepare_tool_result(value, on_receipt=on_receipt) if type(value) is str else value

    prepared = copy(tool)
    prepared.run = run
    return prepared


def prepare_tools(tools, *, on_receipt=None):
    """Copy stock FunctionTools and prepare only successful string results."""
    return [_prepare_tool(tool, on_receipt) for tool in tools]
