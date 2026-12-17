"""Pass only a SharedContext key between two local workflow steps.

Install the Python SDK and one optional framework in the same environment:
  python -m pip install tokenfold==0.7.0
  python -m pip install langgraph==1.3.3  # or crewai==1.15.52, or openai-agents==0.20.0
  python examples/shared_context.py langgraph

No model call or remote store is needed; the Agents SDK recipe invokes its tools directly.
Keep the namespace under application control; a key is not authorization.
"""
import argparse
import asyncio
import json
import os
from pathlib import Path
import tempfile
from typing import TypedDict


VALUE = {"incident": "example-42", "observations": ["disk healthy", "cache warm"]}


def _publish(data_dir: str) -> str:
    from tokenfold import Tokenfold

    with Tokenfold(store=True, namespace="handoff-demo", data_dir=data_dir) as tf:
        return tf.save(VALUE, ttl=60)["key"]


def _consume(data_dir: str, key: str) -> dict:
    from tokenfold import Tokenfold

    with Tokenfold(store=True, namespace="handoff-demo", data_dir=data_dir) as tf:
        value = tf.load(key)
        tf.delete(key)
        return value


def _langgraph(data_dir: str) -> dict:
    os.environ["LANGSMITH_TRACING"] = "false"
    os.environ["LANGCHAIN_TRACING_V2"] = "false"
    from langgraph.graph import END, START, StateGraph

    class State(TypedDict, total=False):
        key: str
        result: dict

    def publish(_state: State) -> State:
        return {"key": _publish(data_dir)}

    def consume(state: State) -> State:
        return {"result": _consume(data_dir, state["key"])}

    graph = StateGraph(State)
    graph.add_node("publish", publish)
    graph.add_node("consume", consume)
    graph.add_edge(START, "publish")
    graph.add_edge("publish", "consume")
    graph.add_edge("consume", END)
    return graph.compile().invoke({"key": ""})["result"]


def _crewai(data_dir: str) -> dict:
    os.environ["CREWAI_DISABLE_TELEMETRY"] = "true"
    os.environ["CREWAI_TRACING_ENABLED"] = "false"
    from crewai.flow.flow import Flow, listen, start

    class HandoffFlow(Flow):
        @start()
        def publish(self):
            return _publish(data_dir)

        @listen(publish)
        def consume(self, key):
            return _consume(data_dir, key)

    return HandoffFlow().kickoff()


async def _agents(data_dir: str) -> dict:
    os.environ["OPENAI_AGENTS_DISABLE_TRACING"] = "1"
    from agents import function_tool
    from agents.tool_context import ToolContext

    @function_tool(failure_error_function=None)
    async def publish() -> str:
        """Publish this demo's approved local payload."""
        return await asyncio.to_thread(_publish, data_dir)

    @function_tool(failure_error_function=None)
    async def consume(key: str) -> str:
        """Load the prior step's key from this demo's namespace."""
        return json.dumps(await asyncio.to_thread(_consume, data_dir, key))

    async def invoke(tool, args: dict) -> str:
        wire = json.dumps(args)
        ctx = ToolContext(
            context=None, tool_name=tool.name,
            tool_call_id=tool.name, tool_arguments=wire,
        )
        return await tool.on_invoke_tool(ctx, wire)

    key = await invoke(publish, {})
    return json.loads(await invoke(consume, {"key": key}))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("framework", choices=("crewai", "langgraph", "agents"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="tokenfold-handoff-") as directory:
        data_dir = str(Path(directory).resolve())
        if args.framework == "agents":
            value = asyncio.run(_agents(data_dir))
        else:
            run = _crewai if args.framework == "crewai" else _langgraph
            value = run(data_dir)
    if value != VALUE:
        raise RuntimeError("Handoff did not preserve the payload")
    print(json.dumps(value))


if __name__ == "__main__":
    main()
