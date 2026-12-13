"""Deterministic provider POST bodies for the loopback latency matrix."""

import json

ROUTES = (
    "/v1/messages",
    "/v1/chat/completions",
    "/v1/responses",
    "/v1beta/models/gemini-2.5-flash:generateContent",
)

_PROMPT = "Run the build and summarize the test results."
_RESULT = "BUILD_LOG_PLACEHOLDER"


def _request(route):
    user = {"role": "user", "content": _PROMPT}
    if route == "/v1/messages":
        return {"model": "claude-sonnet-4-5", "max_tokens": 256, "messages": [
            user,
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call_1", "name": "build", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1", "content": _RESULT}
            ]},
        ]}
    if route == "/v1/chat/completions":
        return {"model": "gpt-4o", "messages": [
            user,
            {"role": "assistant", "tool_calls": [
                {"type": "function", "id": "call_1", "function": {"name": "build", "arguments": "{}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": _RESULT},
        ]}
    if route == "/v1/responses":
        return {"model": "gpt-4o", "input": [
            user,
            {"type": "function_call", "call_id": "call_1", "name": "build", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call_1", "output": _RESULT},
        ]}
    if route == "/v1beta/models/gemini-2.5-flash:generateContent":
        return {"contents": [
            {"role": "user", "parts": [{"text": _PROMPT}]},
            {"role": "model", "parts": [
                {"functionCall": {"name": "build", "args": {}}}
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"name": "build", "response": {"output": _RESULT}}}
            ]},
        ]}
    raise ValueError(f"unknown route: {route}")


def fixture(route, size):
    wire = json.dumps(_request(route), separators=(",", ":")).encode()
    prefix, suffix = wire.split(_RESULT.encode())
    # Pretty JSON inside a tool result exercises the default lossless rewrite, not just bypass.
    result = json.dumps({"suite": "build", "log": _RESULT, "passed": True}, indent=4)
    left, right = json.dumps(result)[1:-1].encode().split(_RESULT.encode())
    prefix += left
    suffix = right + suffix
    available = size - len(prefix) - len(suffix)
    if available < 1:
        raise ValueError("body too small for provider envelope")
    # Slice a log stream at the wire byte limit, never splitting a JSON newline escape.
    block = b"".join(
        f"test build::package_{i:03}::round_trip ... ok\\\\n".encode()
        for i in range(128)
    )
    copies, tail = divmod(available, len(block))
    last = block[:tail]
    last = last.rstrip(b"\\").ljust(len(last), b".")
    return prefix + block * copies + last + suffix


if __name__ == "__main__":
    for path in ROUTES:
        for length in (1_000, 100_000, 1_000_000, 10_000_000):
            body = fixture(path, length)
            assert len(body) == length and body == fixture(path, length)
            value = json.loads(body)
            result = {"messages": lambda: value["messages"][-1]["content"],
                      "input": lambda: value["input"][-1]["output"],
                      "contents": lambda: value["contents"][-1]["parts"][0]["functionResponse"]["response"]["output"]}
            text = next(get() for key, get in result.items() if key in value)
            if isinstance(text, list):
                text = text[0]["content"]
            assert json.loads(text)["log"].startswith("test build::package_000")
    print("All 16 provider latency fixtures are deterministic, exact-size JSON.")
