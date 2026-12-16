"""Lossless preparation of explicitly selected, unsigned ASGI JSON request bodies."""

from collections import deque
from collections.abc import Awaitable, Callable, Mapping, MutableMapping
import json
from os import environ
from typing import Any

from .. import _native
from .._sdk import Protocol

Scope = MutableMapping[str, Any]
Message = MutableMapping[str, Any]
Receive = Callable[[], Awaitable[Message]]
Send = Callable[[Message], Awaitable[None]]
ASGIApp = Callable[[Scope, Receive, Send], Awaitable[None]]

_PROTOCOLS = frozenset({"openai_chat", "openai_responses", "anthropic_messages", "gemini_generate"})
# A body-bound credential, signature, digest, or unknown app header cannot be assumed safe.
_SAFE_HEADERS = frozenset({
    b"content-type", b"content-length", b"host", b"accept", b"accept-encoding",
    b"accept-language", b"user-agent", b"connection", b"cache-control",
})
_MAX_EVENTS = 128
_MAX_CONFIGURED_BYTES = 1024 * 1024
_PLANNING_DEADLINE_MS = 50


class TokenfoldMiddleware:
    """Prepare unsigned POST bodies on explicitly configured ASGI paths."""

    def __init__(self, app: ASGIApp, *, routes: Mapping[str, Protocol],
                 max_body_bytes: int = 32 * 1024) -> None:
        if type(max_body_bytes) is not int or not 1 <= max_body_bytes <= _MAX_CONFIGURED_BYTES:
            raise ValueError("max_body_bytes must be between 1 and 1048576")
        self._app = app
        self._routes = dict(routes)
        for path, protocol in self._routes.items():
            if (not isinstance(path, str) or not path.startswith("/")
                    or any(c in path for c in "*?#")
                    or not isinstance(protocol, str) or protocol not in _PROTOCOLS):
                raise ValueError("routes must map exact absolute paths to supported protocols")
            try:
                path.encode("utf-8")
            except UnicodeError:
                raise ValueError("routes must be UTF-8 paths") from None
        self._max_body_bytes = max_body_bytes

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        protocol = self._protocol(scope)
        headers = scope.get("headers")
        framing = _framing(headers, self._max_body_bytes) if protocol is not None else None
        if protocol is None or framing is None:
            await self._app(scope, receive, send)
            return

        length_index, declared_length = framing
        pending: deque[Message] = deque()

        async def replay() -> Message:
            return pending.popleft() if pending else await receive()

        total = 0
        while len(pending) < _MAX_EVENTS:
            event = await receive()
            pending.append(event)
            body, more = event.get("body", b""), event.get("more_body", False)
            if (event.get("type") != "http.request" or type(body) is not bytes
                    or type(more) is not bool or event.keys() - {"type", "body", "more_body"}):
                break
            total += len(body)
            if total > self._max_body_bytes or (declared_length is not None and total > declared_length):
                break
            if more:
                continue
            if declared_length is None or total == declared_length:
                original = b"".join(event.get("body", b"") for event in pending)
                prepared = _prepare(protocol, original)
                if prepared is not None:
                    pending.clear()
                    pending.append({"type": "http.request", "body": prepared, "more_body": False})
                    if length_index is not None:
                        edited_headers = list(headers)
                        name = edited_headers[length_index][0]
                        edited_headers[length_index] = (name, str(len(prepared)).encode("ascii"))
                        scope = {**scope, "headers": edited_headers}
            break

        await self._app(scope, replay, send)

    def _protocol(self, scope: Scope) -> Protocol | None:
        if (scope.get("type") != "http" or scope.get("method") != "POST"
                or scope.get("root_path") or scope.get("query_string")
                or environ.get("TOKENFOLD_SDK_OFF") == "1"):
            return None
        path = scope.get("path")
        if not isinstance(path, str):
            return None
        protocol = self._routes.get(path)
        if protocol is None:
            return None
        raw_path = scope.get("raw_path")
        return protocol if raw_path is None or raw_path == path.encode("utf-8") else None


def _framing(headers: Any, limit: int) -> tuple[int | None, int | None] | None:
    # Do not consume a one-shot header iterator that the app is entitled to receive.
    if not isinstance(headers, (list, tuple)):
        return None
    is_json = False
    length_index = length = None
    for index, pair in enumerate(headers):
        if not isinstance(pair, (list, tuple)) or len(pair) != 2:
            return None
        name, value = pair
        if not isinstance(name, bytes) or not isinstance(value, bytes):
            return None
        name = name.lower()
        if name not in _SAFE_HEADERS:
            return None
        if name == b"connection" and value.strip().lower() not in (b"close", b"keep-alive"):
            return None
        if name == b"content-type":
            if is_json or len(value) > 128:
                return None
            mime, *parameters = (part.strip() for part in value.lower().split(b";"))
            if (mime != b"application/json"
                    or parameters not in ([], [b"charset=utf-8"], [b'charset="utf-8"'])):
                return None
            is_json = True
        elif name == b"content-length":
            if length is not None or len(value) > 10 or not value.isdigit():
                return None
            length = int(value)
            if not 1 <= length <= limit:
                return None
            length_index = index
    return (length_index, length) if is_json else None


def _no_duplicate_keys(items: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for name, value in items:
        if name in result:
            raise ValueError("ambiguous JSON object")
        result[name] = value
    return result


def _reject_constant(_: str) -> None:
    raise ValueError("invalid JSON constant")


def _prepare(protocol: Protocol, body: bytes) -> bytes | None:
    try:
        original = body.decode("utf-8")
        if not isinstance(json.loads(original, object_pairs_hook=_no_duplicate_keys,
                                     parse_constant=_reject_constant), dict):
            return None
        wire = json.dumps({
            "protocol": protocol,
            "request": original,
            "options": {"mode": "optimize", "fidelity": "lossless", "representation": "json",
                        "compressors": ["json_minify"], "policy": {"deadline_ms": _PLANNING_DEADLINE_MS}},
        })
        result = json.loads(_native._sdk_prepare_request_json(wire))
        if result.get("changed") is not True or result.get("mode") != "optimize" or result.get("fidelity") != "lossless":
            return None
        receipt = result["receipt"]
        edits = [unit for unit in receipt.get("units", [])
                 if unit["sha256_before"] != unit["sha256_after"]]
        if (not edits or receipt.get("retrieval") is not None or result["saved"] <= 0
                or any(unit.get("role") != "tool" or unit.get("lossless_proof") != "json_whitespace_only"
                       for unit in edits)):
            return None
        output = result["output"].encode("utf-8")
        return output if 0 < len(output) < len(body) else None
    except Exception:
        # This is an optional in-process edit, not an application validation or response path.
        return None
