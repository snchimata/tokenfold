"""Run two CrewAI tools locally. Only the key passes between tools."""

import os
from tempfile import TemporaryDirectory

from tokenfold import Tokenfold


def main():
    os.environ["CREWAI_DISABLE_TELEMETRY"] = "true"
    os.environ["OTEL_SDK_DISABLED"] = "true"
    os.environ["CREWAI_TRACING_ENABLED"] = "false"
    from crewai.tools import tool

    with TemporaryDirectory() as directory:
        @tool("save_parts")
        def save_parts(parts: list[str]) -> str:
            """Save a parts list and return the local handoff key."""
            with Tokenfold(store=True, namespace="assembly", data_dir=directory) as tf:
                return tf.save({"parts": parts}, key="next-task", ttl=120)["key"]

        @tool("read_parts")
        def read_parts(key: str) -> list[str]:
            """Read a parts list and clear the completed handoff."""
            with Tokenfold(store=True, namespace="assembly", data_dir=directory) as tf:
                assert tf.keys() == [key]
                parts = tf.load(key)["parts"]
                tf.delete(key)
                assert tf.keys() == []
                return parts

        expected = ["bolt", "washer"]
        key = save_parts.run(parts=expected)
        received = read_parts.run(key=key)
        assert received == expected
        print("handoff ok")


if __name__ == "__main__":
    main()
