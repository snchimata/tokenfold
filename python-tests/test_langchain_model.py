"""Optional installed-package contract: no providers or sampling."""
import json
import unittest
from importlib.util import find_spec
from unittest.mock import AsyncMock, Mock


HAS_CORE = find_spec("langchain_core") is not None
if HAS_CORE:
    from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
    from langchain_core.prompt_values import ChatPromptValue
    from langchain_core.runnables import Runnable
    from langchain_core.tools import StructuredTool, Tool, tool

    from tokenfold.integrations.langchain import TokenfoldChatModel, prepare_tools, tokenfold_node


VALUE = {"items": [{"index": i, "label": "source"} for i in range(64)]}
PRETTY = json.dumps(VALUE, indent=4)


@unittest.skipUnless(HAS_CORE, "install tokenfold[langchain]")
class LangChainModels(unittest.IsolatedAsyncioTestCase):
    def assert_prepared(self, text):
        self.assertLess(len(text), len(PRETTY))
        self.assertEqual(json.loads(text), VALUE)

    async def test_chat_delegates_once_and_keeps_lazy_streams(self):
        source = ToolMessage(content=PRETTY, tool_call_id="call", id="result")
        messages = [HumanMessage(content=PRETTY), source]
        reply = AIMessage(content="done")
        model = Mock()
        model.invoke.return_value = reply
        model.ainvoke = AsyncMock(return_value=reply)
        model.stream.return_value = iter([reply])

        async def tokens():
            yield reply

        model.astream.return_value = tokens()
        receipts = []
        wrapped = TokenfoldChatModel(model, on_receipt=receipts.append)
        self.assertIsInstance(wrapped, Runnable)
        config = {"tags": ["synthetic"]}
        self.assertIs(wrapped.invoke(messages, config, stop=["end"]), reply)
        self.assertIs(await wrapped.ainvoke(messages, config, stop=["end"]), reply)
        self.assertIs(wrapped.stream(messages, config, stop=["end"]), model.stream.return_value)
        self.assertIs(wrapped.astream(messages, config, stop=["end"]), model.astream.return_value)
        for call in (model.invoke, model.ainvoke, model.stream, model.astream):
            call.assert_called_once()
            self.assertEqual(call.call_args.kwargs, {"config": config, "stop": ["end"]})
            sent, = call.call_args.args
            self.assertIs(sent[0], messages[0])
            self.assertEqual(sent[1].tool_call_id, source.tool_call_id)
            self.assert_prepared(sent[1].content)
        self.assertEqual(len(receipts), 4)
        self.assertEqual(source.content, PRETTY)

        bound = wrapped.bind_tools([], tool_choice="none")
        model.bind_tools.assert_called_once_with([], tool_choice="none")
        prompt = ChatPromptValue(messages=messages)
        bound.invoke(prompt)
        self.assert_prepared(model.bind_tools.return_value.invoke.call_args.args[0].messages[1].content)
        self.assertEqual(prompt.messages[1].content, PRETTY)

    async def test_prepare_tools_preserves_schema_artifact_and_async_result_shape(self):
        artifact = object()
        seen = []

        @tool(response_format="content_and_artifact")
        def lookup(key: str):
            """Look up one record."""
            seen.append(key)
            return PRETTY, artifact

        @tool
        async def fetch(key: str):
            """Fetch one record."""
            seen.append(key)
            return PRETTY

        direct = Tool(name="direct", func=lambda text: text, description="direct", return_direct=True)
        schema = {"name": "foreign"}
        copies = prepare_tools([lookup, fetch, direct, schema])
        for copy, original in zip(copies, (lookup, fetch)):
            self.assertIsInstance(copy, StructuredTool)
            self.assertIsNot(copy, original)
            self.assertIs(copy.args_schema, original.args_schema)
            self.assertEqual(copy.tool_call_schema.model_json_schema(), original.tool_call_schema.model_json_schema())
            self.assertEqual(copy.description, original.description)
        self.assertIs(copies[2], direct)
        self.assertIs(copies[3], schema)
        result = copies[0].invoke({"name": "lookup", "type": "tool_call",
                                   "args": {"key": "a"}, "id": "call"})
        self.assertIs(result.artifact, artifact)
        self.assertEqual(result.tool_call_id, "call")
        self.assert_prepared(result.content)
        self.assert_prepared(await copies[1].ainvoke({"key": "b"}))
        self.assertEqual(seen, ["a", "b"])

        payload = {"data": PRETTY}
        raw = Tool(name="raw", func=lambda key: payload, description="raw")
        self.assertIs(prepare_tools([raw])[0].invoke("a"), payload)

    def test_node_never_adds_an_unidentified_result(self):
        result = ToolMessage(content=PRETTY, tool_call_id="c", id=None)
        self.assertEqual(tokenfold_node({"messages": [result]}), {"messages": []})

    @unittest.skipUnless(find_spec("langgraph"), "install langgraph")
    def test_graph_replaces_message_by_id_without_appending(self):
        from langgraph.graph import END, START, MessagesState, StateGraph

        graph = StateGraph(MessagesState)
        graph.add_node("prepare", tokenfold_node)
        graph.add_edge(START, "prepare")
        graph.add_edge("prepare", END)
        messages = [HumanMessage(content="Find it", id="question"),
                    ToolMessage(content=PRETTY, id="result", tool_call_id="a")]
        result = graph.compile().invoke({"messages": messages})
        self.assertEqual([m.id for m in result["messages"]], ["question", "result"])
        self.assert_prepared(result["messages"][1].content)
        self.assertEqual(messages[1].content, PRETTY)
