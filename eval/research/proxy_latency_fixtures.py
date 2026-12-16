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
                {"functionResponse": {"name": "build", "response": _RESULT}}
            ]},
        ]}
    raise ValueError(f"unknown route: {route}")


def fixture_pair(route, size):
    """Build the input and the exact permitted rewrite around the same log bytes."""
    wire = json.dumps(_request(route), separators=(",", ":")).encode()
    prefix, suffix = wire.split(json.dumps(_RESULT).encode())
    result = {"suite": "build", "log": _RESULT, "passed": True}
    pretty = json.dumps(result, indent=4)
    if route.startswith("/v1beta/"):
        # Gemini minifies the response object, not the JSON string inside output.
        unit = {"output": pretty}
        original = json.dumps(unit, indent=4)
        compact = json.dumps(unit, separators=(",", ":"))
    else:
        original = json.dumps(pretty)
        compact = json.dumps(json.dumps(result, separators=(",", ":")))
    available = size - len(prefix) - len(suffix) - len(original) + len(_RESULT)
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
    log = block * copies + last
    return tuple(prefix + unit.encode().replace(_RESULT.encode(), log) + suffix
                 for unit in (original, compact))


if __name__ == "__main__":
    for path in ROUTES:
        for length in (1_000, 100_000, 1_000_000, 10_000_000):
            body, expected = fixture_pair(path, length)
            assert len(body) == length and (body, expected) == fixture_pair(path, length)
            assert len(expected) < length
            outputs = []
            for wire in (body, expected):
                value = json.loads(wire)
                if "contents" in value:
                    part = value["contents"][-1]["parts"][0]
                    text = part["functionResponse"]["response"]["output"]
                elif "input" in value:
                    text = value["input"][-1]["output"]
                else:
                    text = value["messages"][-1]["content"]
                if isinstance(text, list):
                    text = text[0]["content"]
                outputs.append(json.loads(text))
            assert outputs[0] == outputs[1]
            assert outputs[0]["log"].startswith("test build::package_000")
    print("All 16 provider latency fixtures are deterministic, exact-size JSON.")
