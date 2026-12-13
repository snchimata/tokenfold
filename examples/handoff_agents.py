"""Pass a local task to an OpenAI Agents SDK tool without calling a model."""

import asyncio
from tempfile import TemporaryDirectory

from agents import function_tool, set_tracing_disabled
from agents.tool_context import ToolContext
from tokenfold import Tokenfold


@function_tool(failure_error_function=None)
def review(ctx: ToolContext[str]) -> str:
    """Review the stored task. The store path is local context, not a tool argument."""
    with Tokenfold(store=True, namespace="agents", data_dir=ctx.context) as tf:
        task = tf.load("next-task")
        result = ", ".join(task["parts"])
        tf.delete("next-task")
        return result


async def main():
    set_tracing_disabled(True)
    with TemporaryDirectory() as directory:
        with Tokenfold(store=True, namespace="agents", data_dir=directory) as tf:
            tf.save({"parts": ["bolt", "washer"]}, key="next-task", ttl=120)
            assert tf.keys() == ["next-task"]

        ctx = ToolContext(context=directory, tool_name=review.name,
                          tool_call_id="local-review", tool_arguments="{}")
        result = await review.on_invoke_tool(ctx, ctx.tool_arguments)
        assert result == "bolt, washer"
        with Tokenfold(store=True, namespace="agents", data_dir=directory) as tf:
            assert tf.keys() == []
    print("handoff ok")


if __name__ == "__main__":
    asyncio.run(main())
