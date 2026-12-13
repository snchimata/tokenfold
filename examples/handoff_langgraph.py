"""Pass a local handoff key, not the stored result, through graph state."""

import os
from tempfile import TemporaryDirectory
from typing import TypedDict

from tokenfold import Tokenfold


class State(TypedDict, total=False):
    key: str
    count: int


def main():
    os.environ["LANGSMITH_TRACING"] = "false"
    os.environ["LANGCHAIN_TRACING_V2"] = "false"
    from langgraph.graph import END, START, StateGraph

    with TemporaryDirectory() as directory:
        def produce(state: State):
            with Tokenfold(store=True, namespace="assembly", data_dir=directory) as tf:
                saved = tf.save({"parts": ["bolt", "washer"]}, key="next-task", ttl=120)
                return {"key": saved["key"]}

        def consume(state: State):
            with Tokenfold(store=True, namespace="assembly", data_dir=directory) as tf:
                key = state["key"]
                assert tf.keys() == [key]
                parts = tf.load(key)["parts"]
                tf.delete(key)
                assert not tf.keys()
                return {"count": len(parts)}

        graph = StateGraph(State)
        graph.add_node("produce", produce)
        graph.add_node("consume", consume)
        graph.add_edge(START, "produce")
        graph.add_edge("produce", "consume")
        graph.add_edge("consume", END)
        result = graph.compile().invoke({})
        assert result == {"key": "next-task", "count": 2}
        print("handoff ok")


if __name__ == "__main__":
    main()
