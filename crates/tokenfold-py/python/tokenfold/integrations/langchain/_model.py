"""Opt-in LangChain runnables. Only tool result strings enter Tokenfold."""

from functools import wraps

from langchain_core.messages import ToolMessage
from langchain_core.prompt_values import ChatPromptValue
from langchain_core.runnables import Runnable
from langchain_core.tools import StructuredTool, Tool

from .._tools import _PROTECTED, prepare_tool_result
from ._messages import prepare_tool_messages


class TokenfoldChatModel(Runnable):
    """Prepare ToolMessage content before dispatch, without consuming the model's output."""

    def __init__(self, llm, *, on_receipt=None):
        self.llm = llm
        self.on_receipt = on_receipt

    def _prepare(self, value):
        if isinstance(value, ChatPromptValue):
            messages = prepare_tool_messages(value.messages, on_receipt=self.on_receipt)
            return value.model_copy(update={"messages": messages})
        if type(value) in (list, tuple):
            return prepare_tool_messages(value, on_receipt=self.on_receipt)
        return value

    def invoke(self, input, config=None, **kwargs):
        return self.llm.invoke(self._prepare(input), config=config, **kwargs)

    async def ainvoke(self, input, config=None, **kwargs):
        return await self.llm.ainvoke(self._prepare(input), config=config, **kwargs)

    def stream(self, input, config=None, **kwargs):
        return self.llm.stream(self._prepare(input), config=config, **kwargs)

    def astream(self, input, config=None, **kwargs):
        return self.llm.astream(self._prepare(input), config=config, **kwargs)

    def bind_tools(self, tools, **kwargs):
        return TokenfoldChatModel(self.llm.bind_tools(tools, **kwargs), on_receipt=self.on_receipt)


def _prepare_tool(tool, on_receipt):
    if type(tool) not in (StructuredTool, Tool) or tool.return_direct or tool.name.casefold() in _PROTECTED:
        return tool

    def prepare(result):
        if tool.response_format == "content_and_artifact":
            if type(result) is tuple and len(result) == 2 and type(result[0]) is str:
                return prepare_tool_result(result[0], on_receipt=on_receipt), result[1]
            return result
        return prepare_tool_result(result, on_receipt=on_receipt) if type(result) is str else result

    # Preserve signatures for injected callbacks and RunnableConfig. Never rerun a tool.
    updates = {}
    if tool.func is not None:
        @wraps(tool.func)
        def run(*args, **kwargs):
            return prepare(tool.func(*args, **kwargs))

        updates["func"] = run
    if tool.coroutine is not None:
        @wraps(tool.coroutine)
        async def arun(*args, **kwargs):
            return prepare(await tool.coroutine(*args, **kwargs))

        updates["coroutine"] = arun
    return tool.model_copy(update=updates)


def prepare_tools(tools, *, on_receipt=None):
    """Copy stock LangChain tools without altering their input schema or native result types."""
    return [_prepare_tool(tool, on_receipt) for tool in tools]


def tokenfold_node(state, *, on_receipt=None):
    """LangGraph MessagesState update: replace by ID, never append an ID-less duplicate."""
    tools = [m for m in state["messages"] if type(m) is ToolMessage and m.id]
    prepared = prepare_tool_messages(tools, on_receipt=on_receipt)
    return {"messages": [new for old, new in zip(tools, prepared, strict=True) if old is not new]}
